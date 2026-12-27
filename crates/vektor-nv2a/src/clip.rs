//! Clip transformed positions before dividing by W. The guest has already
//! applied its viewport matrix, so X and Y planes are pixel bounds times W.
//! Vulkan receives the original inputs and clips after its vertex stage.
use super::graph::Vertex;
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateResult},
};

const Z_MAX: f64 = 16777215.;
const MIN_W: f64 = 1e-30;

#[derive(Clone, Copy)]
pub(super) struct Submitted {
    pub raster: Vertex,
    pub homogeneous: Option<Position>,
}
#[derive(Clone, Copy)]
pub(super) struct Position {
    pub xyzw: [f32; 4],
    pub stq: [f32; 3],
}
vektor_common::state_fields!(Position { xyzw, stq }, |v| v
    .xyzw
    .iter()
    .chain(&v.stq)
    .all(|x| x.is_finite())
    && v.stq[2] > 0.);
impl Snapshot for Submitted {
    fn encode(&self, out: &mut Vec<u8>) {
        self.raster.encode(out);
        self.homogeneous.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        Ok(Self {
            raster: input.read()?,
            homogeneous: if input.version() >= 24 {
                input.read()?
            } else {
                None
            },
        })
    }
}
impl Position {
    pub fn outside(self) -> bool {
        let [x, y, z, w] = self.xyzw;
        w < MIN_W as f32
            || x.abs() > 8192. * w
            || y.abs() > 8192. * w
            || z < 0.
            || z > Z_MAX as f32 * w
    }
}
impl Submitted {
    pub fn outside(self) -> bool {
        self.homogeneous.is_some_and(Position::outside)
    }
}

#[derive(Clone, Copy)]
struct Varying {
    p: [f64; 4],
    color: [f64; 4],
    tex: [f64; 3],
}
impl From<Submitted> for Varying {
    fn from(v: Submitted) -> Self {
        let r = v.raster;
        let (p, tex) = if let Some(h) = v.homogeneous {
            (h.xyzw.map(f64::from), h.stq.map(f64::from))
        } else {
            ([r.x as f64 / 16., r.y as f64 / 16., r.z as f64, 1.], r.stq)
        };
        Self {
            p,
            tex,
            color: r.color.map(f64::from),
        }
    }
}
impl Varying {
    fn distance(self, plane: usize, [left, right, top, bottom]: [f64; 4]) -> f64 {
        let [x, y, z, w] = self.p;
        match plane {
            0 => w - MIN_W,
            1 => z,
            2 => Z_MAX * w - z,
            3 => x - left * w,
            4 => right * w - x,
            5 => y - top * w,
            _ => bottom * w - y,
        }
    }
    fn crossing(a: Self, b: Self, da: f64, db: f64) -> Self {
        // Symmetric weights give adjacent triangles the same intersection
        // even if their common edge was traversed in opposite directions.
        let (u, v) = (db.abs(), da.abs());
        let mix = |a: f64, b: f64| (a * u + b * v) / (u + v);
        Self {
            p: std::array::from_fn(|i| mix(a.p[i], b.p[i])),
            color: std::array::from_fn(|i| mix(a.color[i], b.color[i])),
            tex: std::array::from_fn(|i| mix(a.tex[i], b.tex[i])),
        }
    }
    fn project(self) -> GuestResult<Vertex> {
        let [x, y, z, w] = self.p;
        if w <= 0. || !w.is_finite() {
            return Err(Fault::Unsupported("degenerate clip position"));
        }
        let xy = |v: f64| (v / w * 16.).round().clamp(-131072., 131072.) as i64;
        Ok(Vertex {
            x: xy(x),
            y: xy(y),
            z: (z / w).round().clamp(0., Z_MAX) as i64,
            color: self.color.map(|c| c.round() as u8),
            stq: self.tex.map(|v| v / w),
        })
    }
}

pub(super) fn triangles(
    input: [Submitted; 3],
    clip: [u32; 2],
    mut emit: impl FnMut([Vertex; 3]) -> GuestResult<()>,
) -> GuestResult<()> {
    let [x, y] = clip;
    let bounds = [
        x & 65535,
        (x & 65535) + (x >> 16),
        y & 65535,
        (y & 65535) + (y >> 16),
    ]
    .map(f64::from);
    let initial = input.map(Varying::from);
    // Each plane can add at most one vertex to a convex polygon.
    let mut old = [initial[0]; 10];
    let mut new = old;
    old[..3].copy_from_slice(&initial);
    let mut n = 3;
    for plane in 0..7 {
        let mut used = 0;
        let mut push = |v| {
            *new.get_mut(used)
                .ok_or(Fault::Unsupported("clip polygon overflow"))? = v;
            used += 1;
            Ok::<(), Fault>(())
        };
        let mut a = old[n - 1];
        let mut da = a.distance(plane, bounds);
        for &b in &old[..n] {
            let db = b.distance(plane, bounds);
            if (da < 0. && db > 0.) || (da > 0. && db < 0.) {
                let mut v = Varying::crossing(a, b, da, db);
                if plane == 0 {
                    v.p[3] = MIN_W;
                }
                push(v)?;
            }
            if db >= 0. {
                push(b)?;
            }
            a = b;
            da = db;
        }
        if used < 3 {
            return Ok(());
        }
        n = used;
        std::mem::swap(&mut old, &mut new);
    }
    let first = old[0].project()?;
    let mut prev = old[1].project()?;
    for &v in &old[2..n] {
        let next = v.project()?;
        emit([first, prev, next])?;
        prev = next;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn v(p: [f32; 4], color: u8, uv: [f32; 3]) -> Submitted {
        Submitted {
            raster: Vertex {
                color: [color; 4],
                ..Default::default()
            },
            homogeneous: Some(Position { xyzw: p, stq: uv }),
        }
    }
    #[test]
    fn clip_preserves_uv_and_color_before_projective_divide() {
        let a = v([0., 0., -1., 1.], 0, [0., 0., 1.]);
        let b = v([8., 0., 1., 3.], 200, [1., 0., 1.]);
        let c = v([0., 4., 1., 1.], 40, [0., 1., 1.]);
        let mut corners = vec![];
        triangles([a, b, c], [4 << 16; 2], |tri| {
            corners.extend(tri);
            Ok(())
        })
        .unwrap();
        assert_eq!(corners.len(), 6);
        let cross = corners.iter().find(|p| p.x == 32 && p.y == 0).unwrap();
        assert_eq!(cross.color, [100; 4]);
        assert_eq!(cross.stq, [0.25, 0., 0.5]);
        assert_eq!(cross.z, 0);
    }
    #[test]
    fn rejects_fully_hidden_and_bounds_extreme_crossings() {
        for (z, w) in [(1., -1.), (1., 0.), (-1., 1.), (16777216., 1.)] {
            let tri =
                [[0., 0.], [1., 0.], [0., 1.]].map(|[x, y]| v([x, y, z, w], 255, [0., 0., 1.]));
            triangles(tri, [4 << 16; 2], |_| panic!("hidden triangle escaped")).unwrap();
        }
        let tri =
            [[-1e20, 1.], [2., 1.], [1., 4.]].map(|[x, y]| v([x, y, 1., 1.], 200, [0., 0., 1.]));
        let mut n = 0;
        triangles(tri, [4 << 16; 2], |p| {
            n += 1;
            assert!(
                p.iter()
                    .all(|v| (0..=64).contains(&v.x) && (0..=64).contains(&v.y))
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 2);
    }
}
