//! Libretro Vulkan interface v5. The frontend submits our command buffer
//! before its own draw. One upload buffer and image per frontend sync index.
mod abi;
mod cache;
mod graphics;
use self::abi::*;
use super::{Frontend, HEIGHT, Video, WIDTH, guard};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

const SET_HW_RENDER: u32 = 14;
const GET_HW_RENDER_INTERFACE: u32 = 41 | 0x10000;
const VULKAN: u32 = 6;
const FORMAT: u32 = 44; // B8G8R8A8_UNORM
const PIXELS: usize = WIDTH * HEIGHT;
const BYTES: u64 = (PIXELS * 4) as u64;
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Scale {
    #[default]
    X1 = 1,
    X2,
    X3,
    X4,
}
impl Scale {
    pub(super) fn extent(self) -> [u32; 3] {
        [WIDTH as u32 * self as u32, HEIGHT as u32 * self as u32, 1]
    }
    fn color_bytes(self) -> u64 {
        BYTES * self as u64 * self as u64
    }
}
const COLOR: [u32; 5] = [1, 0, 1, 0, 1];
const SHADER_READ: u32 = 5;
const TRANSFER_DST: u32 = 7;
type Result<T> = std::result::Result<T, &'static str>;

#[repr(C)]
#[derive(Default)]
struct Callback {
    kind: u32,
    reset: Option<extern "C" fn()>,
    framebuffer: usize,
    proc: usize,
    depth: bool,
    stencil: bool,
    bottom_left: bool,
    major: u32,
    minor: u32,
    cache: bool,
    destroy: Option<extern "C" fn()>,
    debug: bool,
}

pub(super) fn negotiate(f: &Frontend) -> bool {
    let mut cb = Callback {
        kind: VULKAN,
        reset: Some(reset),
        destroy: Some(destroy),
        major: 1,
        ..Callback::default()
    };
    f.environment(SET_HW_RENDER, &mut cb)
}
extern "C" fn reset() {
    guard(|f| {
        // A reset without a preceding destroy denotes context loss. The old
        // device is no longer callable and owns any outstanding allocations.
        f.vulkan = None;
        let mut ptr: *const Interface = null();
        if !f.environment(GET_HW_RENDER_INTERFACE, &mut ptr) || ptr.is_null() {
            f.message(3, "frontend did not provide a Vulkan interface");
            return;
        }
        // SAFETY: The interface starts with two u32 fields. Check them before
        // accessing the version-specific prefix supplied by the frontend.
        let result = unsafe {
            let header = ptr.cast::<u32>();
            if *header != 0 || *header.add(1) != 5 {
                Err("expected Vulkan interface v5")
            } else {
                Renderer::new(*ptr)
            }
        };
        match result {
            Ok(mut renderer) => {
                if f.draw && !renderer.can_draw {
                    f.draw = false;
                    if let Some(session) = &mut f.session {
                        session.machine.enable_replay(false);
                    }
                    f.message(
                        2,
                        "Vulkan render target formats unavailable, using transfer scanout",
                    );
                }
                if let Some(path) = f.pipeline_root.as_deref().filter(|_| f.draw) {
                    renderer.cache = cache::Cache::open(path, &renderer.vk, &renderer.api);
                    match &renderer.cache {
                        Some(cache) if cache.restored => {
                            f.message(1, "Vulkan pipeline cache restored")
                        }
                        Some(_) => f.message(1, "Vulkan pipeline cache cold"),
                        None => f.message(2, "Vulkan pipeline cache unavailable"),
                    }
                }
                f.vulkan = Some(renderer);
                f.message(1, "Vulkan v5 context ready");
            }
            Err(err) => f.message(3, err),
        }
    })
}
extern "C" fn destroy() {
    guard(|f| f.release_vulkan())
}

impl Frontend {
    pub(super) fn release_vulkan(&mut self) {
        if let Some(v) = self.vulkan.take() {
            if let Err(err) = v.shutdown() {
                if err.kind() == std::io::ErrorKind::UnexpectedEof {
                    self.message(2, &format!("Discarded {err}"));
                } else {
                    self.message(2, &format!("Vulkan pipeline cache write failed ({err})"));
                }
            }
        }
    }
}

fn check(status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err("Vulkan command failed")
    }
}
fn memory_type(props: &MemoryProperties, req: &Requirements, flags: u32) -> Option<u32> {
    (0..props.types.min(32))
        .find(|&i| req.types & (1 << i) != 0 && props.properties[i as usize][0] & flags == flags)
}

#[derive(Default)]
struct Frame {
    scale: Scale,
    buffer: u64,
    upload: u64,
    image: u64,
    storage: u64,
    view: u64,
    pool: u64,
    cmd: usize,
    presented: Option<Box<Presented>>,
    graphics: Option<graphics::Graphics>,
}
impl Frame {
    fn view_info(&self) -> ViewInfo {
        ViewInfo {
            image: self.image,
            ty: 1,
            format: FORMAT,
            range: COLOR,
            ..Default::default()
        }
    }
    /// Only called with a fresh frame on a live context. Assign handles
    /// after successful Vulkan calls so failed setup unwinds cleanly.
    fn init(&mut self, v: &Interface, a: &Api, props: &MemoryProperties, draw: bool) -> Result<()> {
        let d = v.device;
        let mut req = Requirements::default();
        let alloc = |requirements: &Requirements, flags: u32| -> Result<u64> {
            let index =
                memory_type(props, requirements, flags).ok_or("no suitable Vulkan memory type")?;
            let info = AllocateInfo {
                size: requirements.size,
                index,
                ..Default::default()
            };
            let mut handle = 0;
            // SAFETY: memory type and size are from this resource on this device.
            check(unsafe { (a.allocate)(d, &info, null(), &mut handle) })?;
            Ok(handle)
        };
        let mut h = 0;
        // SAFETY: Vulkan structures use the matching C layouts and sTypes.
        // No resource is submitted until the full frame has been initialized.
        unsafe {
            let buffer = BufferInfo {
                size: if draw {
                    graphics::capacity(self.scale)
                } else {
                    BYTES
                },
                usage: if draw { 1 | 0x10 | 0x80 } else { 1 },
                ..Default::default()
            };
            check((a.create_buffer)(d, &buffer, null(), &mut h))?;
            self.buffer = h;
            (a.buffer_requirements)(d, h, &mut req);
            self.upload = alloc(&req, 6)?; // HOST_VISIBLE | HOST_COHERENT
            check((a.bind_buffer)(d, self.buffer, self.upload, 0))?;

            let image = ImageInfo {
                flags: 8,
                ty: 1,
                format: FORMAT,
                extent: self.scale.extent(),
                levels: 1,
                layers: 1,
                samples: 1,
                usage: 1 | 2 | 4 | if draw { 16 } else { 0 },
                ..Default::default()
            };
            check((a.create_image)(d, &image, null(), &mut h))?;
            self.image = h;
            (a.image_requirements)(d, h, &mut req);
            self.storage = alloc(
                &req,
                if memory_type(props, &req, 1).is_some() {
                    1
                } else {
                    0
                },
            )?;
            check((a.bind_image)(d, h, self.storage, 0))?;
            check((a.create_view)(d, &self.view_info(), null(), &mut h))?;
            self.view = h;
            let pool = PoolInfo {
                family: v.family,
                ..Default::default()
            };
            check((a.create_pool)(d, &pool, null(), &mut h))?;
            self.pool = h;
            let info = CommandInfo {
                pool: h,
                count: 1,
                ..Default::default()
            };
            check((a.allocate_commands)(d, &info, &mut self.cmd))?;
        }
        Ok(())
    }
    fn free(self, v: &Interface, a: &Api) {
        // SAFETY: this index is idle or was never submitted. Vulkan permits
        // null handles for destruction. The pool owns its command buffer.
        unsafe {
            (a.destroy_pool)(v.device, self.pool, null());
            if let Some(g) = self.graphics {
                g.free(v.device, a);
            }
            (a.destroy_view)(v.device, self.view, null());
            (a.destroy_image)(v.device, self.image, null());
            (a.free)(v.device, self.storage, null());
            (a.destroy_buffer)(v.device, self.buffer, null());
            (a.free)(v.device, self.upload, null());
        }
    }
    fn record(&self, v: &Interface, a: &Api, pixels: &[u32]) -> Result<()> {
        if pixels.len() != PIXELS || self.scale != Scale::X1 {
            return Err("invalid Vulkan scanout dimensions");
        }
        let mut mapped = null_mut();
        let cmd = self.cmd;
        // SAFETY: wait_sync_index completed before reusing this slot. The
        // coherent mapping has exactly BYTES writable bytes, with no aliases.
        unsafe {
            check((a.map)(v.device, self.upload, 0, BYTES, 0, &mut mapped))?;
            let dst = std::slice::from_raw_parts_mut(mapped.cast::<u32>(), PIXELS);
            for (out, &pixel) in dst.iter_mut().zip(pixels) {
                *out = (pixel | 0xff00_0000).to_le();
            }
            (a.unmap)(v.device, self.upload);
            check((a.reset_pool)(v.device, self.pool, 0))?;
            check((a.begin)(
                cmd,
                &BeginInfo {
                    flags: 1,
                    ..Default::default()
                },
            ))?;
            self.transfer(a, self.image, 0, self.scale.extent(), false);
            check((a.end)(cmd))?;
        }
        Ok(())
    }
    // SAFETY: caller is recording the current slot with enough uploaded
    // bytes for this tightly packed image, after waiting for slot reuse.
    unsafe fn transfer(
        &self,
        a: &Api,
        image: u64,
        offset: u64,
        extent: [u32; 3],
        attachment: bool,
    ) {
        let cmd = self.cmd;
        unsafe {
            let transition = |src, dst, old, new, src_access, dst_access| {
                let barrier = Barrier {
                    src_access,
                    dst_access,
                    old,
                    new,
                    image,
                    range: COLOR,
                    src_family: u32::MAX,
                    dst_family: u32::MAX,
                    ..Default::default()
                };
                (a.barrier)(cmd, src, dst, 0, 0, null(), 0, null(), 1, &barrier);
            };
            // Discard the whole previous image. Copy a tightly packed frame,
            // then make transfer writes visible to sampling or attachment loads.
            transition(1, 0x1000, 0, TRANSFER_DST, 0, 0x1000);
            let region = CopyRegion {
                offset,
                row_length: 0,
                image_height: 0,
                layers: [1, 0, 0, 1],
                origin: [0; 3],
                extent,
            };
            (a.copy)(cmd, self.buffer, image, TRANSFER_DST, 1, &region);
            if attachment {
                transition(0x1000, 0x400, TRANSFER_DST, 2, 0x1000, 0x180);
            } else {
                transition(0x1000, 0x80, TRANSFER_DST, SHADER_READ, 0x1000, 0x20);
            }
        }
    }
}

pub(super) struct Renderer {
    vk: Interface,
    can_draw: bool,
    cache: Option<cache::Cache>,
    api: Api,
    props: MemoryProperties,
    frames: BTreeMap<(u32, Scale), Frame>,
}
impl Renderer {
    unsafe fn new(v: Interface) -> Result<Self> {
        if v.instance == 0
            || v.gpu == 0
            || v.device == 0
            || v.queue == 0
            || v.get_index.is_none()
            || v.index_mask.is_none()
            || v.commands.is_none()
            || v.wait.is_none()
            || v.set_image.is_none()
            || v.lock.is_none()
            || v.unlock.is_none()
        {
            return Err("incomplete Vulkan interface");
        }
        let mut props = MemoryProperties::default();
        let mut color = [0; 3];
        let mut depth = [0; 3];
        // SAFETY: the live frontend context supplies both dispatch tables and GPU.
        let api = unsafe { Api::load(&v)? };
        unsafe {
            (api.memory)(v.gpu, &mut props);
            (api.format)(v.gpu, FORMAT, &mut color);
            (api.format)(v.gpu, 126, &mut depth);
        }
        Ok(Self {
            vk: v,
            cache: None,
            can_draw: color[1] & 0x1181 == 0x1181 && depth[1] & 0x200 != 0,
            api,
            props,
            frames: BTreeMap::new(),
        })
    }
    pub(super) fn present(
        &mut self,
        pixels: &[u32],
        video: Video,
        draw: bool,
        scale: Scale,
        pass: Option<&vektor_core::replay::RenderPass>,
    ) -> Result<()> {
        let v = &self.vk;
        let a = &self.api;
        // SAFETY: these callbacks and the opaque handle are valid from reset
        // through context destruction. The frontend fences this exact slot.
        let index = unsafe {
            let i = v.get_index.unwrap()(v.handle);
            if i >= 32 || v.index_mask.unwrap()(v.handle) & (1 << i) == 0 {
                return Err("invalid Vulkan sync index");
            }
            v.wait.unwrap()(v.handle);
            i
        };
        // Keep native transfer images separate from scaled render targets.
        // A mixed workload can alternate paths without reallocating every frame.
        let pass = pass.filter(|_| draw);
        let scale = if pass.is_some() { scale } else { Scale::X1 };
        let frame = match self.frames.entry((index, scale)) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let mut frame = Frame {
                    scale,
                    ..Frame::default()
                };
                if let Err(err) = frame.init(v, a, &self.props, draw) {
                    frame.free(v, a);
                    return Err(err);
                }
                e.insert(frame)
            }
        };
        if let Some(scene) = pass {
            if frame
                .graphics
                .as_ref()
                .is_some_and(|g| !g.compatible(scene))
            {
                // SAFETY: wait_sync_index fenced the last use of this pool.
                check(unsafe { (a.reset_pool)(v.device, frame.pool, 0) })?;
                if let Some(g) = frame.graphics.take() {
                    g.free(v.device, a);
                }
            }
            let mut g = match frame.graphics.take() {
                Some(g) => g,
                None => {
                    let mut g = graphics::Graphics::default();
                    if let Err(e) = g.setup(frame, v, a, &self.props, scene) {
                        g.free(v.device, a);
                        return Err(e);
                    }
                    g
                }
            };
            let result = g.record(
                frame,
                v,
                a,
                scene,
                self.cache.as_ref().map_or(0, |c| c.handle),
            );
            frame.graphics = Some(g);
            result?;
        } else {
            frame.record(v, a, pixels)?;
        }
        // RetroArch can reuse this descriptor for a screenshot or paused frame.
        // Keep its address stable even when the map grows or the core moves.
        let image = Presented {
            view: frame.view,
            layout: SHADER_READ,
            info: frame.view_info(),
        };
        let presented = frame.presented.get_or_insert_with(|| Box::new(image));
        // SAFETY: the descriptor lives until context teardown. The image and
        // command buffer live until at least the next wait on this index.
        unsafe {
            v.commands.unwrap()(v.handle, 1, &frame.cmd);
            v.set_image.unwrap()(v.handle, presented.as_ref(), 0, null(), u32::MAX);
            let [w, h, _] = scale.extent();
            video(usize::MAX as *const c_void, w, h, 0);
        }
        Ok(())
    }
    fn shutdown(self) -> std::io::Result<()> {
        let v = self.vk;
        // SAFETY: called while the supplied context is still alive. Serialize
        // device idle with frontend queue submission before destroying images.
        unsafe {
            v.lock.unwrap()(v.handle);
            (self.api.idle)(v.device);
            v.unlock.unwrap()(v.handle);
        }
        for frame in self.frames.into_values() {
            frame.free(&v, &self.api);
        }
        self.cache.map_or(Ok(()), |c| c.close(v.device, &self.api))
    }
}
