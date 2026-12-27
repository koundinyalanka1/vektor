//! Fixed transform registers are independent of the programmable constants.
//! Lower the composed transform to four DP4s. Diffuse lighting runs once per
//! input vertex and supplies v3 to both CPU execution and host replay.
use super::*;

type Vec3 = [f32; 3];
type Matrix = [Vector; 4];

const ID: Matrix = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

/// Constants c[0..4] use hardware slots 96..100.
pub(super) const PROGRAM: [[u32; 4]; 7] = [
    [0, 0x00ec001b, 0x0836186c, 0x280007f8],
    [0, 0x00ec201b, 0x0836186c, 0x240007f8],
    [0, 0x00ec401b, 0x0836186c, 0x220007f8],
    [0, 0x00ec601b, 0x0836186c, 0x210007f8],
    [0, 0x0020001b, 0x0436106c, 0x2070f800],
    [0, 0x0020061b, 0x0836106c, 0x2070f818],
    [0, 0x0020121b, 0x0836106c, 0x2070f849],
];

#[derive(Clone, Copy)]
struct Light {
    ambient: Vec3,
    diffuse: Vec3,
    infinite: Vec3,
    position: Vec3,
    attenuation: Vec3,
    range: f32,
}
impl Default for Light {
    fn default() -> Self {
        Self {
            ambient: [0.; 3],
            diffuse: [0.; 3],
            infinite: [0., 0., 1.],
            position: [0.; 3],
            attenuation: [1., 0., 0.],
            range: f32::MAX,
        }
    }
}
vektor_common::state_fields!(Light {
    ambient,
    diffuse,
    infinite,
    position,
    attenuation,
    range
});

pub(super) struct Fixed {
    composite: Option<Matrix>,
    projection: Option<Matrix>,
    model: Matrix,
    normal: [Vector; 3],
    scale: Vector,
    offset: Vector,
    lighting: bool,
    normalize: bool,
    material: u32,
    emission: Vec3,
    scene: Vec3,
    alpha: f32,
    mask: u32,
    lights: [Light; 8],
}
impl Default for Fixed {
    fn default() -> Self {
        Self {
            composite: None,
            projection: None,
            model: ID,
            normal: [ID[0], ID[1], ID[2]],
            scale: [1.; 4],
            offset: [0.; 4],
            lighting: false,
            normalize: false,
            material: 0,
            emission: [0.; 3],
            scene: [0.; 3],
            alpha: 1.,
            mask: 0,
            lights: [Light::default(); 8],
        }
    }
}
vektor_common::state_fields!(
    Fixed {
        composite,
        projection,
        model,
        normal,
        scale,
        offset,
        lighting,
        normalize,
        material,
        emission,
        scene,
        alpha,
        mask,
        lights
    },
    |s| s.mask <= 65535 && (0..8).all(|i| s.mask >> (2 * i) & 3 != 3) && s.material & !0x15 == 0
);

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn unit(v: Vec3, len: f32) -> Vec3 {
    if len > 0. {
        v.map(|f| f / len)
    } else {
        [0.; 3]
    }
}
fn xyz(v: Vector) -> Vec3 {
    [v[0], v[1], v[2]]
}
fn point(m: Matrix, p: Vector) -> Vec3 {
    from_fn(|i| dot(xyz(m[i]), xyz(p)) + m[i][3] * p[3])
}
fn mul(a: Matrix, b: Matrix) -> Matrix {
    from_fn(|i| from_fn(|j| (0..4).map(|n| a[i][n] * b[n][j]).sum()))
}

impl Fixed {
    pub fn enabled(&self) -> bool {
        self.lighting || self.composite.is_some() || self.projection.is_some()
    }
    pub fn set(&mut self, offset: u16, value: u32) -> GuestResult<()> {
        let v = f32::from_bits(value);
        let i = usize::from(offset / 4);
        match offset {
            0x298 if value & !0x15 == 0 => self.material = value,
            0x314 => self.lighting = value != 0,
            0x3a4 => self.normalize = value != 0,
            0x3a8..=0x3b0 => self.emission[i - 0x3a8 / 4] = v,
            0x3b4 => self.alpha = v,
            0x3b8 if value == 0 => (),
            0x3bc if value <= 65535 && (0..8).all(|j| value >> (2 * j) & 3 != 3) => {
                self.mask = value
            }
            0x440..=0x47c => self.projection.get_or_insert(ID)[i / 4 % 4][i % 4] = v,
            0x480..=0x4bc => self.model[i / 4 % 4][i % 4] = v,
            0x580..=0x5ac => self.normal[i / 4 % 4][i % 4] = v,
            0x680..=0x6bc => self.composite.get_or_insert(ID)[i / 4 % 4][i % 4] = v,
            0xa10..=0xa18 => self.scene[i % 4] = v,
            0xa20..=0xa2c => self.offset[i % 4] = v,
            0xaf0..=0xafc => self.scale[i % 4] = v,
            0x1000..=0x13fc => {
                let light = &mut self.lights[(i / 32) % 8];
                match i % 32 {
                    n @ 0..=2 => light.ambient[n] = v,
                    n @ 3..=5 => light.diffuse[n - 3] = v,
                    9 => light.range = v,
                    n @ 13..=15 => light.infinite[n - 13] = v,
                    n @ 23..=25 => light.position[n - 23] = v,
                    n @ 26..=28 => light.attenuation[n - 26] = v,
                    _ => return Err(Fault::Unsupported("fixed light parameter")),
                }
            }
            _ => return Err(Fault::Unsupported("fixed transform state")),
        }
        Ok(())
    }
    pub fn constants(&self) -> Box<Constants> {
        let m = self
            .composite
            .unwrap_or_else(|| mul(self.projection.unwrap_or(ID), self.model));
        let mut constants = Box::new([[0.; 4]; 192]);
        for i in 0..3 {
            constants[96 + i] = from_fn(|j| self.scale[i] * m[i][j] + self.offset[i] * m[3][j]);
        }
        constants[99] = m[3];
        constants
    }
    pub fn color(&self, input: &Inputs) -> Vector {
        let diffuse = input[3];
        if !self.lighting {
            return diffuse;
        }
        let vertex = xyz(diffuse);
        let mut normal = self.normal.map(|row| dot(xyz(row), xyz(input[2])));
        if self.normalize {
            normal = unit(normal, dot(normal, normal).sqrt());
        }
        let eye = point(self.model, input[0]);
        let emission = if self.material & 1 != 0 {
            vertex
        } else {
            self.emission
        };
        let ambient = if self.material & 4 != 0 {
            vertex
        } else {
            [1.; 3]
        };
        let material = if self.material & 16 != 0 {
            vertex
        } else {
            [1.; 3]
        };
        let mut out: Vec3 = from_fn(|i| emission[i] + self.scene[i] * ambient[i]);
        for (j, l) in self.lights.iter().enumerate() {
            let (direction, weight) = match self.mask >> (2 * j) & 3 {
                1 => (l.infinite, 1.),
                2 => {
                    let delta = from_fn(|i| l.position[i] - eye[i]);
                    let distance = dot(delta, delta).sqrt();
                    if distance > l.range {
                        continue;
                    }
                    let denominator = dot(l.attenuation, [1., distance, distance * distance]);
                    if denominator <= 0. {
                        continue;
                    }
                    (unit(delta, distance), denominator.recip())
                }
                _ => continue,
            };
            let cosine = dot(direction, normal).max(0.);
            for i in 0..3 {
                out[i] +=
                    weight * (l.ambient[i] * ambient[i] + l.diffuse[i] * material[i] * cosine);
            }
        }
        let a = if self.material & 16 != 0 {
            diffuse[3]
        } else {
            self.alpha
        };
        [out[0], out[1], out[2], a].map(|v| v.clamp(0., 1.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_light_uses_eye_position_range_and_attenuation() {
        let mut f = Fixed::default();
        f.set(0x314, 1).unwrap();
        f.set(0x3bc, 2 << 2).unwrap();
        f.set(0x108c, 1f32.to_bits()).unwrap();
        f.set(0x10e4, 3f32.to_bits()).unwrap();
        f.set(0x10ec, 0.5f32.to_bits()).unwrap();
        let mut inputs = [[0.; 4]; 16];
        inputs[0] = [0., 0., 1., 1.];
        inputs[2] = [0., 0., 1., 0.];
        assert_eq!(f.color(&inputs), [0.5, 0., 0., 1.]);
        f.set(0x10a4, 1f32.to_bits()).unwrap();
        assert_eq!(f.color(&inputs), [0., 0., 0., 1.]);
        assert!(f.set(0x3bc, 3).is_err());
    }

    #[test]
    fn viewport_folds_into_matrix_rows_after_restore_and_keeps_program_constants() {
        let mut tr = Transform::default();
        tr.method(0x1ea4, 96).unwrap();
        tr.method(0xb80, 99f32.to_bits()).unwrap();
        tr.fixed_method(0x48c, 2f32.to_bits()).unwrap(); // model translate x
        tr.fixed_method(0x440, 3f32.to_bits()).unwrap(); // scale x
        tr.fixed_method(0xaf0, 2f32.to_bits()).unwrap();
        tr.fixed_method(0xa20, 5f32.to_bits()).unwrap();
        tr.inputs()[0] = [1., 2., 3., 1.];
        let mut data = vec![];
        tr.encode(&mut data);
        let mut tr = Transform::decode(&mut Decoder::new(&data)).unwrap();
        let out = tr.run(&mut 32, tr.color()).unwrap();
        assert_eq!(out[0], [23., 2., 3., 1.]);
        assert!(tr.current_program().unwrap().1.replayable());
        tr.method(0x1e94, 2).unwrap();
        assert_eq!(tr.constants()[96][0], 99.);
    }
}
