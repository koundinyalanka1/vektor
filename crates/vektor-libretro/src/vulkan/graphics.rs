//! Geometry-shader-free replay of complete Kelvin triangle batches. All
//! resources here belong to a single frontend sync index.
use super::*;
use vektor_core::replay::{Modules, Pipeline, RenderPass, Sampler};
const DEPTH: u32 = 126; // D32_SFLOAT
const OFFSET: u64 = 4096;
const FACTORS: u64 = 3328;
const FACTOR_BYTES: u64 = vektor_core::replay::FACTOR_BYTES as u64;
const _: () = assert!(FACTORS + FACTOR_BYTES <= OFFSET);
const TEXTURE: u64 = OFFSET + 65536 * 64;
const INITIAL: u64 = TEXTURE + 512 * 512 * 4;
pub(super) fn capacity(scale: Scale) -> u64 {
    INITIAL + scale.color_bytes()
}

/// Expand a preserved guest surface before loading the scaled attachment.
/// Each original pixel occupies a square of host pixels, with no edge bleed.
fn expand(src: &[u8], dst: &mut [u8], scale: Scale) {
    if scale == Scale::X1 {
        dst.copy_from_slice(src);
        return;
    }
    let n = scale as usize;
    let pitch = WIDTH * 4 * n;
    for (input, output) in src
        .chunks_exact(WIDTH * 4)
        .zip(dst.chunks_exact_mut(pitch * n))
    {
        let (row, rest) = output.split_at_mut(pitch);
        for (pixel, block) in input.chunks_exact(4).zip(row.chunks_exact_mut(4 * n)) {
            for p in block.chunks_exact_mut(4) {
                p.copy_from_slice(pixel);
            }
        }
        for target in rest.chunks_exact_mut(pitch) {
            target.copy_from_slice(row);
        }
    }
}
fn ptr<T>(v: &T) -> usize {
    std::ptr::from_ref(v) as usize
}

#[derive(Default)]
pub(super) struct Graphics {
    area: [u32; 4],
    depth: u64,
    memory: u64,
    view: u64,
    pass: u64,
    framebuffer: u64,
    descriptors: u64,
    layout: u64,
    pool: u64,
    set: u64,
    shaders: Vec<[u64; 2]>,
    codes: Vec<Modules>,
    sampling: Option<Sampler>,
    texture: u64,
    tex_memory: u64,
    tex_view: u64,
    sampler: u64,
    preserve: bool,
    pipelines: BTreeMap<Pipeline, u64>,
}

impl Graphics {
    pub fn compatible(&self, scene: &RenderPass) -> bool {
        scene.sampler() == self.sampling
            && self.preserve == scene.initial_color.is_some()
            && scene
                .materials
                .iter()
                .map(|m| &m.modules)
                .eq(self.codes.iter())
    }
    pub fn setup(
        &mut self,
        frame: &Frame,
        v: &Interface,
        a: &Api,
        props: &MemoryProperties,
        scene: &RenderPass,
    ) -> Result<()> {
        // A cache checksum is not an authenticity guarantee. Only submit code
        // matching the supported translator output, even in a writable cache.
        if !scene.valid_modules() {
            return Err("unexpected Vulkan shader data");
        }
        let [width, height, _] = frame.scale.extent();
        self.area = [0, 0, width, height];
        let d = v.device;
        let mut h = 0;
        // SAFETY: all structures and their referenced slices remain alive
        // until the synchronous create/update calls return. This slot owns
        // each successful handle and destroys partial setup on failure.
        unsafe {
            let image = ImageInfo {
                ty: 1,
                format: DEPTH,
                extent: frame.scale.extent(),
                levels: 1,
                layers: 1,
                samples: 1,
                usage: 32,
                ..Default::default()
            };
            check((a.create_image)(d, &image, null(), &mut h))?;
            self.depth = h;
            let mut req = Requirements::default();
            (a.image_requirements)(d, h, &mut req);
            let index = memory_type(props, &req, 1)
                .or_else(|| memory_type(props, &req, 0))
                .ok_or("Vulkan depth memory unavailable")?;
            let allocation = AllocateInfo {
                size: req.size,
                index,
                ..Default::default()
            };
            check((a.allocate)(d, &allocation, null(), &mut h))?;
            self.memory = h;
            check((a.bind_image)(d, self.depth, h, 0))?;
            let info = ViewInfo {
                image: self.depth,
                ty: 1,
                format: DEPTH,
                range: [2, 0, 1, 0, 1],
                ..Default::default()
            };
            check((a.create_view)(d, &info, null(), &mut h))?;
            self.view = h;

            self.sampling = scene.sampler();
            if let Some(t) = self.sampling {
                let image = ImageInfo {
                    ty: 1,
                    format: FORMAT,
                    extent: [t.width, t.height, 1],
                    levels: 1,
                    layers: 1,
                    samples: 1,
                    usage: 2 | 4,
                    ..Default::default()
                };
                check((a.create_image)(d, &image, null(), &mut h))?;
                self.texture = h;
                (a.image_requirements)(d, h, &mut req);
                let index = memory_type(props, &req, 1)
                    .or_else(|| memory_type(props, &req, 0))
                    .ok_or("Vulkan texture memory unavailable")?;
                let allocation = AllocateInfo {
                    size: req.size,
                    index,
                    ..Default::default()
                };
                check((a.allocate)(d, &allocation, null(), &mut h))?;
                self.tex_memory = h;
                check((a.bind_image)(d, self.texture, h, 0))?;
                let view = ViewInfo {
                    image: self.texture,
                    ty: 1,
                    format: FORMAT,
                    range: COLOR,
                    ..Default::default()
                };
                check((a.create_view)(d, &view, null(), &mut h))?;
                self.tex_view = h;
                let sample = SamplerInfo {
                    mag: t.linear.into(),
                    min: t.linear.into(),
                    u: t.wrap[0] - 1,
                    v: t.wrap[1] - 1,
                    w: 2,
                    ..Default::default()
                };
                check((a.create_sampler)(d, &sample, null(), &mut h))?;
                self.sampler = h;
            }
            self.preserve = scene.initial_color.is_some();
            let color = Attachment {
                format: FORMAT,
                samples: 1,
                load: u32::from(!self.preserve),
                initial: if self.preserve { 2 } else { 0 },
                store: 0,
                stencil_load: 2,
                stencil_store: 1,
                final_layout: 2,
                ..Default::default()
            };
            let attachment = [
                color,
                Attachment {
                    format: DEPTH,
                    initial: 0,
                    load: 1,
                    store: 1,
                    final_layout: 3,
                    ..color
                },
            ];
            let rgb = [0u32, 2];
            let z = [1u32, 3];
            let subpass = Subpass {
                colors: 1,
                color: ptr(&rgb),
                depth: ptr(&z),
                ..Default::default()
            };
            let pass = RenderInfo {
                attachments: 2,
                attachment: ptr(&attachment),
                subpasses: 1,
                subpass: ptr(&subpass),
                ..Default::default()
            };
            check((a.create_pass)(d, &pass, null(), &mut h))?;
            self.pass = h;
            let views = [frame.view, self.view];
            let fb = FramebufferInfo {
                pass: h,
                attachments: 2,
                attachment: ptr(&views),
                width,
                height,
                layers: 1,
                ..Default::default()
            };
            check((a.create_fb)(d, &fb, null(), &mut h))?;
            self.framebuffer = h;

            let binding = Binding {
                binding: 0,
                ty: 6,
                count: 1,
                stages: 1,
                samplers: 0,
            };
            let binding = [
                binding,
                Binding {
                    binding: 1,
                    ty: 6,
                    count: 1,
                    stages: 16,
                    samplers: 0,
                },
                Binding {
                    binding: 2,
                    ty: 1,
                    count: 1,
                    stages: 16,
                    samplers: 0,
                },
            ];
            let textures = u32::from(self.sampling.is_some());
            let desc = DescriptorLayout {
                bindings: 2 + textures,
                binding: ptr(&binding),
                ..Default::default()
            };
            check((a.create_set_layout)(d, &desc, null(), &mut h))?;
            self.descriptors = h;
            let pipeline = LayoutInfo {
                layouts: 1,
                layout: ptr(&self.descriptors),
                ..Default::default()
            };
            check((a.create_layout)(d, &pipeline, null(), &mut h))?;
            self.layout = h;
            let sizes = [[6u32, 2], [1, 1]];
            let pool = DescriptorPool {
                max_sets: 1,
                types: 1 + textures,
                sizes: ptr(&sizes),
                ..Default::default()
            };
            check((a.create_sets)(d, &pool, null(), &mut h))?;
            self.pool = h;
            let allocation = DescriptorAlloc {
                pool: h,
                layouts: 1,
                layout: ptr(&self.descriptors),
                ..Default::default()
            };
            check((a.allocate_set)(d, &allocation, &mut h))?;
            self.set = h;
            let uniform = [frame.buffer, 0, 194 * 16];
            let write = DescriptorWrite {
                set: h,
                count: 1,
                ty: 6,
                buffer: ptr(&uniform),
                ..Default::default()
            };
            let factors = [frame.buffer, FACTORS, FACTOR_BYTES];
            let image = ImageBinding {
                sampler: self.sampler,
                view: self.tex_view,
                layout: SHADER_READ,
            };
            let writes = [
                write,
                DescriptorWrite {
                    set: h,
                    binding: 1,
                    count: 1,
                    ty: 6,
                    buffer: ptr(&factors),
                    ..Default::default()
                },
                DescriptorWrite {
                    set: h,
                    binding: 2,
                    count: 1,
                    ty: 1,
                    image: ptr(&image),
                    ..Default::default()
                },
            ];
            (a.update_set)(d, 2 + textures, writes.as_ptr(), 0, null());
            for m in &scene.materials {
                self.codes.push(m.modules.clone());
                self.shaders.push([0; 2]);
                let pair = self.shaders.last_mut().unwrap();
                for (i, words) in [&m.modules.0, &m.modules.1].into_iter().enumerate() {
                    let info = ShaderInfo {
                        size: words.len() * 4,
                        code: words.as_ptr() as usize,
                        ..Default::default()
                    };
                    check((a.create_shader)(d, &info, null(), &mut h))?;
                    pair[i] = h;
                }
            }
        }
        Ok(())
    }
    fn pipeline(&self, d: usize, a: &Api, cache: u64, state: Pipeline) -> Result<u64> {
        let stage = |index: usize, stage| ShaderStage {
            stage,
            module: self.shaders[state.material][index],
            name: c"main".as_ptr() as usize,
            ..Default::default()
        };
        let stages = [stage(0, 1), stage(1, 16)];
        let binding = [0u32, 64, 0];
        // R32G32B32A32_SFLOAT position, diffuse, TEX0 and normal. All attributes
        // originate in expanded, range-checked Vektor triangles.
        let attrs = [
            [0u32, 0, 109, 0],
            [3, 0, 109, 16],
            [9, 0, 109, 32],
            [2, 0, 109, 48],
        ];
        let vertex = VertexInfo {
            bindings: 1,
            binding: ptr(&binding),
            attributes: attrs.len() as u32,
            attribute: ptr(&attrs),
            ..Default::default()
        };
        let assembly = AssemblyInfo {
            topology: 3,
            ..Default::default()
        };
        let vp = [0f32, 0., self.area[2] as f32, self.area[3] as f32, 0., 1.];
        let viewport = ViewportInfo {
            viewports: 1,
            viewport: ptr(&vp),
            scissors: 1,
            scissor: ptr(&self.area),
            ..Default::default()
        };
        let raster = RasterInfo {
            cull: u32::from(state.cull_front) | (u32::from(state.cull_back) << 1),
            front: u32::from(state.clockwise),
            line_width: 1.,
            ..Default::default()
        };
        let samples = SampleInfo {
            samples: 1,
            ..Default::default()
        };
        let depth = DepthInfo {
            test: state.depth.into(),
            write: state.write.into(),
            compare: u32::from(state.compare),
            max: 1.,
            ..Default::default()
        };
        let color = ColorBlend {
            enable: state.blend.into(),
            src: 6,
            dst: 7,
            write: 7,
            ..Default::default()
        };
        let blend = BlendInfo {
            attachments: 1,
            attachment: ptr(&color),
            ..Default::default()
        };
        let info = GraphicsInfo {
            stages: 2,
            stage: ptr(&stages),
            vertex: ptr(&vertex),
            assembly: ptr(&assembly),
            viewport: ptr(&viewport),
            raster: ptr(&raster),
            samples: ptr(&samples),
            depth: ptr(&depth),
            blend: ptr(&blend),
            layout: self.layout,
            pass: self.pass,
            index: -1,
            ..Default::default()
        };
        let mut handle = 0;
        // SAFETY: the two stages use this descriptor layout and vertex stride.
        // All pipeline state arrays are local through the creation call.
        check(unsafe { (a.create_graphics)(d, cache, 1, &info, null(), &mut handle) })?;
        Ok(handle)
    }

    pub fn record(
        &mut self,
        frame: &Frame,
        v: &Interface,
        a: &Api,
        pass: &RenderPass,
        cache: u64,
    ) -> Result<()> {
        let cmd = frame.cmd;
        let bytes = std::mem::size_of_val(pass.vertices.as_slice());
        if bytes as u64 > TEXTURE - OFFSET
            || pass
                .initial_color
                .as_ref()
                .is_some_and(|c| c.len() != BYTES as usize)
            || pass.image.as_ref().is_some_and(|im| {
                im.pixels.len() != im.sampler.width as usize * im.sampler.height as usize
                    || im.pixels.len() > 512 * 512
            })
            || pass.trailing_clears.iter().any(|r| {
                let [x, y, w, h] = r.area;
                w == 0
                    || h == 0
                    || x.saturating_add(w) > WIDTH as u32
                    || y.saturating_add(h) > HEIGHT as u32
            })
            || pass.batches.iter().any(|b| {
                b.pipeline.material >= self.shaders.len()
                    || b.first as u64 + b.count as u64 > pass.vertices.len() as u64
            })
        {
            return Err("Vulkan replay range");
        }
        for b in &pass.batches {
            if !self.pipelines.contains_key(&b.pipeline) {
                let pipeline = self.pipeline(v.device, a, cache, b.pipeline)?;
                self.pipelines.insert(b.pipeline, pipeline);
            }
        }
        let mut mapped = null_mut();
        // SAFETY: wait_sync_index completed. The vertex range fits this
        // coherent allocation, separate from the std140 normalization vector.
        unsafe {
            check((a.map)(
                v.device,
                frame.upload,
                0,
                capacity(frame.scale),
                0,
                &mut mapped,
            ))?;
            let base = mapped.cast::<u8>();
            base.write_bytes(0, OFFSET as usize);
            if let Some(rows) = &pass.constants {
                std::ptr::copy_nonoverlapping(rows.as_ptr(), base.cast(), 192);
            }
            std::ptr::copy_nonoverlapping(
                pass.factors.as_ptr(),
                base.add(FACTORS as usize).cast(),
                pass.factors.len(),
            );
            if let Some(image) = &pass.image {
                std::ptr::copy_nonoverlapping(
                    image.pixels.as_ptr(),
                    base.add(TEXTURE as usize).cast(),
                    image.pixels.len(),
                );
            }
            if let Some(color) = &pass.initial_color {
                let dst = std::slice::from_raw_parts_mut(
                    base.add(INITIAL as usize),
                    frame.scale.color_bytes() as usize,
                );
                expand(color, dst, frame.scale);
            }
            let scale = [2. / WIDTH as f32, 2. / HEIGHT as f32, 1. / 16777215., 1.];
            std::ptr::copy_nonoverlapping(scale.as_ptr(), base.add(192 * 16).cast(), 4);
            let uv = match pass.sampler() {
                Some(s) if !s.normalized => [1. / s.width as f32, 1. / s.height as f32, 1., 1.],
                _ => [1.0f32; 4],
            };
            std::ptr::copy_nonoverlapping(uv.as_ptr(), base.add(193 * 16).cast(), 4);
            std::ptr::copy_nonoverlapping(
                pass.vertices.as_ptr().cast::<u8>(),
                base.add(OFFSET as usize),
                bytes,
            );
            (a.unmap)(v.device, frame.upload);
            check((a.reset_pool)(v.device, frame.pool, 0))?;
            check((a.begin)(
                cmd,
                &BeginInfo {
                    flags: 1,
                    ..Default::default()
                },
            ))?;
            if self.preserve {
                frame.transfer(a, frame.image, INITIAL, frame.scale.extent(), true);
            }
            if let Some(t) = self.sampling {
                frame.transfer(a, self.texture, TEXTURE, [t.width, t.height, 1], false);
            }
            let mut clear = [pass.clear, [pass.depth, 0., 0., 0.]];
            clear[0][3] = 1.;
            let begin = RenderBegin {
                pass: self.pass,
                framebuffer: self.framebuffer,
                area: self.area,
                values: 2,
                clear: ptr(&clear),
                ..Default::default()
            };
            (a.begin_pass)(cmd, &begin, 0);
            (a.bind_vertex)(cmd, 0, 1, &frame.buffer, &OFFSET);
            (a.bind_sets)(cmd, 0, self.layout, 0, 1, &self.set, 0, null());
            for batch in &pass.batches {
                (a.bind_pipeline)(cmd, 0, self.pipelines[&batch.pipeline]);
                (a.draw)(cmd, batch.count, 1, batch.first, 0);
            }
            // SAFETY: validated native rectangles scale within this pass.
            // Both descriptors live until the Vulkan call returns.
            for r in &pass.trailing_clears {
                let color = ClearAttachment {
                    aspect: 1,
                    attachment: 0,
                    color: r.color,
                };
                let rect = ClearRect {
                    area: r.area.map(|n| n * frame.scale as u32),
                    layer: 0,
                    layers: 1,
                };
                (a.clear_rects)(cmd, 1, &color, 1, &rect);
            }
            (a.end_pass)(cmd);
            let barrier = Barrier {
                src_access: 0x100,
                dst_access: 0x20,
                old: 2,
                new: SHADER_READ,
                image: frame.image,
                range: COLOR,
                src_family: u32::MAX,
                dst_family: u32::MAX,
                ..Default::default()
            };
            (a.barrier)(cmd, 0x400, 0x80, 0, 0, null(), 0, null(), 1, &barrier);
            check((a.end)(cmd))?;
        }
        Ok(())
    }
    pub fn free(self, d: usize, a: &Api) {
        // SAFETY: slot is idle. Release references before the resources below.
        unsafe {
            for pipeline in self.pipelines.into_values() {
                (a.destroy_graphics)(d, pipeline, null());
            }
            for shader in self.shaders.into_iter().flatten() {
                (a.destroy_shader)(d, shader, null());
            }
            (a.destroy_sets)(d, self.pool, null());
            (a.destroy_sampler)(d, self.sampler, null());
            (a.destroy_view)(d, self.tex_view, null());
            (a.destroy_image)(d, self.texture, null());
            (a.free)(d, self.tex_memory, null());
            (a.destroy_layout)(d, self.layout, null());
            (a.destroy_set_layout)(d, self.descriptors, null());
            (a.destroy_fb)(d, self.framebuffer, null());
            (a.destroy_pass)(d, self.pass, null());
            (a.destroy_view)(d, self.view, null());
            (a.destroy_image)(d, self.depth, null());
            (a.free)(d, self.memory, null());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn color_load_expands_rows_and_preserves_channel_order() {
        let src: Vec<u8> = (0..BYTES)
            .map(|i| ((i / 4 / WIDTH as u64) * 73 + i) as u8)
            .collect();
        for scale in [Scale::X1, Scale::X2, Scale::X3, Scale::X4] {
            let n = scale as usize;
            let mut dst = vec![0; scale.color_bytes() as usize];
            expand(&src, &mut dst, scale);
            assert_eq!(capacity(scale), INITIAL + dst.len() as u64);
            for y in 0..HEIGHT * n {
                for x in [0, n - 1, n, WIDTH * n / 2 - 1, WIDTH * n - 1] {
                    let from = 4 * (y / n * WIDTH + x / n);
                    let to = 4 * (y * WIDTH * n + x);
                    assert_eq!(src[from..from + 4], dst[to..to + 4]);
                }
            }
        }
    }
}
