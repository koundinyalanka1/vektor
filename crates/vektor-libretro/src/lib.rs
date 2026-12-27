//! All FFI calls are synchronous. The frontend owns callbacks, C strings passed
//! in, and output structs. A nonblocking lock rejects recursive machine access.
mod abi;
mod vulkan;
use abi::*;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{LazyLock, Mutex};
use vektor_common::{AUDIO_FRAMES, AUDIO_HZ, FPS, HEIGHT, Pad, RamSize, WIDTH};
use vektor_core::{State, XboxCore};

struct Session {
    pending: Vec<i16>,
    machine: XboxCore,
    path: Option<PathBuf>,
    save: Option<PathBuf>,
    system: Option<PathBuf>,
    ram: RamSize,
}
#[derive(Default)]
struct Frontend {
    env: Option<Environment>,
    video: Option<Video>,
    audio: Option<Audio>,
    batch: Option<Batch>,
    poll: Option<Poll>,
    rumble: Option<Rumble>,
    motors: [[u16; 2]; 4],
    input: Option<Input>,
    log: Option<Log>,
    session: Option<Session>,
    unplugged: [bool; 4],
    auto_aspect: bool,
    wide: bool,
    hardware: bool,
    draw: bool,
    scale: vulkan::Scale,
    reported_draw: bool,
    pipeline_root: Option<PathBuf>,
    vulkan: Option<vulkan::Renderer>,
}
static FRONTEND: LazyLock<Mutex<Frontend>> = LazyLock::new(Mutex::default);
fn guard<T: Default>(action: impl FnOnce(&mut Frontend) -> T) -> T {
    let Ok(mut state) = FRONTEND.try_lock() else {
        return T::default();
    };
    match catch_unwind(AssertUnwindSafe(|| action(&mut state))) {
        Ok(v) => v,
        Err(payload) => {
            // Even a panic payload may have a panicking destructor.
            std::mem::forget(payload);
            state.stop_motors();
            state.session = None;
            T::default()
        }
    }
}
impl Frontend {
    // SAFETY: Private call sites pair each command with its libretro.h payload.
    fn environment<T>(&self, cmd: u32, data: &mut T) -> bool {
        self.env
            .is_some_and(|cb| unsafe { cb(cmd, std::ptr::from_mut(data).cast()) })
    }
    fn message(&self, level: i32, s: &str) {
        if let (Some(cb), Ok(text)) = (self.log, CString::new(s)) {
            // SAFETY: Use a literal format even for guest-controlled paths and errors.
            unsafe { cb(level, c"[Vektor] %s\n".as_ptr(), text.as_ptr()) }
        }
    }
    fn option_is(&self, key: &CStr, value: &CStr) -> bool {
        let mut v = Variable {
            key: key.as_ptr(),
            value: null(),
        };
        self.environment(GET_VARIABLE,&mut v) && !v.value.is_null() &&
        // SAFETY: The frontend owns the returned string until the next environment call.
        unsafe{CStr::from_ptr(v.value)==value}
    }
    fn geometry(&self) -> Geometry {
        let [max_width, max_height, _] = if self.draw && self.hardware {
            self.scale
        } else {
            vulkan::Scale::default()
        }
        .extent();
        Geometry {
            width: WIDTH as u32,
            height: HEIGHT as u32,
            max_width,
            max_height,
            aspect: if self.wide { 16. / 9. } else { 4. / 3. },
        }
    }
    fn directory(&self, cmd: u32) -> Option<PathBuf> {
        let mut root: *const c_char = null();
        if self.environment(cmd, &mut root) && !root.is_null() {
            // SAFETY: Copy the frontend's path before the next environment call.
            unsafe { CStr::from_ptr(root) }
                .to_str()
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        } else {
            None
        }
    }
    fn load(&mut self, path: Option<PathBuf>) -> bool {
        if !self.environment(SET_PIXEL_FORMAT, &mut 1u32) {
            self.message(3, "XRGB8888 required");
            return false;
        }
        self.auto_aspect = self.option_is(c"vektor_aspect", c"Auto");
        self.wide = self.option_is(c"vektor_aspect", c"16:9");
        let ram = if self.option_is(c"vektor_ram", c"128") {
            RamSize::Debug
        } else {
            RamSize::Retail
        };
        let save = self.directory(GET_SAVE_DIRECTORY);
        let mut system = self.directory(GET_SYSTEM_DIRECTORY);
        let mut machine = match XboxCore::load_with_saves(path.as_deref(), ram, save.as_deref()) {
            Ok(m) => m,
            Err(e) => {
                self.message(3, &format!("load failed: {e}"));
                return false;
            }
        };
        if let Err(e) = machine.set_system_directory(system.as_deref()) {
            system = None;
            self.message(2, &format!("system partition unavailable: {e}"));
        }
        machine.set_dsp(self.option_is(c"vektor_dsp", c"enabled"));
        machine.set_fast_fpu(self.option_is(c"vektor_fast_fpu", c"enabled"));
        self.pipeline_root = None;
        if self.option_is(c"vektor_shader_cache", c"enabled") {
            match save.as_deref() {
                Some(root) => {
                    if let Err(error) = machine.set_shader_cache(Some(root)) {
                        self.message(2, &format!("SPIR-V cache disabled: {error}"));
                    } else {
                        self.pipeline_root = Some(root.to_path_buf());
                    }
                }
                None => self.message(2, "SPIR-V cache requires a save directory"),
            }
        }
        self.draw = self.option_is(c"vektor_renderer", c"vulkan-draw");
        self.scale = if self.option_is(c"vektor_scale", c"4x") {
            vulkan::Scale::X4
        } else if self.option_is(c"vektor_scale", c"3x") {
            vulkan::Scale::X3
        } else if self.option_is(c"vektor_scale", c"2x") {
            vulkan::Scale::X2
        } else {
            vulkan::Scale::X1
        };
        self.reported_draw = false;
        self.hardware = self.draw || self.option_is(c"vektor_renderer", c"vulkan");
        if self.hardware && !vulkan::negotiate(self) {
            self.hardware = false;
            self.message(2, "frontend declined Vulkan, using XRGB8888");
        }
        if self.auto_aspect {
            self.wide = machine.widescreen();
        }
        machine.enable_replay(self.hardware && self.draw);
        let descriptor = Descriptor {
            flags: 4,
            ptr: machine.ram_ptr().cast(),
            offset: 0,
            start: 0,
            select: 0,
            disconnect: 0,
            len: machine.ram().len(),
            addrspace: null(),
        };
        self.stop_motors();
        self.session = Some(Session {
            pending: Vec::new(),
            machine,
            path,
            ram,
            save,
            system,
        });
        self.environment(
            SET_MEMORY_MAPS,
            &mut MemoryMap {
                descriptors: &descriptor,
                count: 1,
            },
        );
        self.message(
            1,
            if self.hardware {
                "loaded, 640x480 Vulkan scanout requested"
            } else {
                "loaded, 640x480 XRGB8888, 60 Hz"
            },
        );
        true
    }
    fn set_motors(&mut self, target: [[u16; 2]; 4]) {
        let Some(set) = self.rumble else {
            return;
        };
        for (port, pair) in target.into_iter().enumerate() {
            for (motor, strength) in pair.into_iter().enumerate() {
                if self.motors[port][motor] != strength {
                    // SAFETY: The frontend supplies the callback at initialization.
                    // 0 and 1 are RETRO_RUMBLE_STRONG and RETRO_RUMBLE_WEAK.
                    if unsafe { set(port as u32, motor as u32, strength) } {
                        self.motors[port][motor] = strength;
                    }
                }
            }
        }
    }
    fn stop_motors(&mut self) {
        self.set_motors([[0; 2]; 4]);
    }
    fn pad(&self, port: usize) -> Pad {
        let Some(input) = self.input else {
            return Pad::default();
        };
        if self.unplugged[port] {
            return Pad::default();
        }
        // SAFETY: Port 0..3. Device 1 is joypad and 5 is analog.
        let get = |device, index, id| unsafe { input(port as u32, device, index, id) };
        let mut p = Pad::default();
        for id in 0..16 {
            if get(1, 0, id) != 0 {
                p.buttons |= 1 << id
            }
        }
        for n in 0..4 {
            p.axes[n as usize] = get(5, n / 2, n % 2)
        }
        for i in 0..2 {
            p.triggers[i as usize] = (get(5, 2, 12 + i).max(0) as u32 * 255 / 32767) as u8
        }
        p
    }
    fn run(&mut self) {
        if self.session.is_none() {
            return;
        }
        let mut changed = false;
        let previous = self.wide;
        if self.environment(GET_VARIABLE_UPDATE, &mut changed) && changed {
            self.auto_aspect = self.option_is(c"vektor_aspect", c"Auto");
            self.wide = self.option_is(c"vektor_aspect", c"16:9");
        }
        if self.auto_aspect {
            self.wide = self
                .session
                .as_ref()
                .is_some_and(|s| s.machine.widescreen());
        }
        if self.wide != previous {
            self.environment(SET_GEOMETRY, &mut self.geometry());
        }
        // SAFETY: All buffers below live for the entire synchronous callback.
        if let Some(poll) = self.poll {
            unsafe { poll() }
        }
        let pads = std::array::from_fn(|port| self.pad(port));
        let session = self.session.as_mut().unwrap();
        let m = &mut session.machine;
        for (port, unplugged) in self.unplugged.iter().enumerate() {
            m.connect_controller(port, !unplugged);
        }
        let first = !matches!(m.state(), State::Faulted(_));
        let error = m.run_frame(pads).err();
        let eip = m.eip();
        let mut present_error = None;
        let mut submitted = None;
        unsafe {
            if let Some(cb) = self.batch {
                // Keep up to three 60 Hz batches, retaining the newest samples if
                // the frontend stalls. Guest DMA timing never waits on the host.
                let pending = &mut session.pending;
                if error.is_some() {
                    pending.clear();
                }
                if pending.is_empty() {
                    let frames = cb(m.audio().as_ptr(), AUDIO_FRAMES).min(AUDIO_FRAMES);
                    pending.extend_from_slice(&m.audio()[2 * frames..]);
                } else {
                    pending.extend_from_slice(m.audio());
                    let drop = pending.len().saturating_sub(6 * AUDIO_FRAMES);
                    pending.drain(..drop);
                    let frames = pending.len() / 2;
                    let accepted = cb(pending.as_ptr(), frames).min(frames);
                    pending.drain(..2 * accepted);
                }
            } else if let Some(cb) = self.audio {
                for sample in session.pending.chunks_exact(2) {
                    cb(sample[0], sample[1]);
                }
                session.pending.clear();
                for sample in m.audio().chunks_exact(2) {
                    cb(sample[0], sample[1])
                }
            }
            if let Some(cb) = self.video {
                if self.hardware {
                    if let Some(renderer) = &mut self.vulkan {
                        let pass = m.render_pass();
                        if let Err(err) =
                            renderer.present(m.video(), cb, self.draw, self.scale, pass)
                        {
                            present_error = Some(err);
                            cb(null(), WIDTH as u32, HEIGHT as u32, 0);
                        } else if !self.reported_draw {
                            submitted = pass.map(|p| p.vertices.len() / 3);
                        }
                    } else {
                        cb(null(), WIDTH as u32, HEIGHT as u32, 0);
                    }
                } else {
                    cb(
                        m.video().as_ptr().cast(),
                        WIDTH as u32,
                        HEIGHT as u32,
                        WIDTH * 4,
                    );
                }
            }
        }
        let debug_log = m.take_debug_log();
        let motors = m.rumble();
        self.set_motors(motors);
        for line in debug_log {
            self.message(1, &format!("guest DbgPrint {line}"));
        }
        if let Some(n) = submitted {
            self.reported_draw = true;
            let [w, h, _] = self.scale.extent();
            self.message(
                1,
                &format!("Vulkan draw submitted {n} triangles at {w}x{h}"),
            );
        }
        if let Some(err) = present_error {
            self.message(3, err);
            self.release_vulkan();
        }
        if let (true, Some(e)) = (first, error) {
            self.message(3, &format!("guest stopped at {eip:08x}: {e}"))
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn retro_api_version() -> u32 {
    1
}
#[unsafe(no_mangle)]
extern "C" fn retro_get_region() -> u32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn retro_set_environment(cb: Option<Environment>) {
    guard(|f| {
        f.env = cb;
        f.environment(SET_SUPPORT_NO_GAME, &mut true);
        let mut vars = [
            Variable {
                key: c"vektor_ram".as_ptr(),
                value: c"RAM in MB (restart); 64|128".as_ptr(),
            },
            Variable {
                key: c"vektor_dsp".as_ptr(),
                value: c"Experimental MCPX DSP interpreter (restart); disabled|enabled".as_ptr(),
            },
            Variable {
                key: c"vektor_fast_fpu".as_ptr(),
                value: c"Use fast f64 x87 arithmetic (restart); disabled|enabled".as_ptr(),
            },
            Variable {
                key: c"vektor_renderer".as_ptr(),
                value: c"Scanout (restart); software|vulkan|vulkan-draw".as_ptr(),
            },
            Variable {
                key: c"vektor_scale".as_ptr(),
                value: c"Vulkan draw resolution (restart); 1x|2x|3x|4x".as_ptr(),
            },
            Variable {
                key: c"vektor_shader_cache".as_ptr(),
                value: c"Cache shaders and Vulkan pipelines on disk (restart); disabled|enabled"
                    .as_ptr(),
            },
            Variable {
                key: c"vektor_aspect".as_ptr(),
                value: c"Aspect ratio; Auto|4:3|16:9".as_ptr(),
            },
            Variable {
                key: null(),
                value: null(),
            },
        ];
        f.environment(SET_VARIABLES, &mut vars);
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_init() {
    guard(|f| {
        let mut log: Option<Log> = None;
        if f.environment(GET_LOG_INTERFACE, &mut log) {
            f.log = log
        }
        let mut interface = RumbleInterface::default();
        if f.environment(GET_RUMBLE_INTERFACE, &mut interface) {
            f.rumble = interface.set_rumble_state;
        }
        f.message(1, "initialized Rust interpreter");
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_deinit() {
    guard(|f| {
        f.stop_motors();
        f.release_vulkan();
        *f = Frontend::default();
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_get_system_info(out: *mut SystemInfo) {
    if !out.is_null() {
        // SAFETY: The caller provides one writable retro_system_info.
        unsafe {
            out.write(SystemInfo {
                name: c"Vektor".as_ptr(),
                version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
                extensions: c"xbe|iso|xiso".as_ptr(),
                need_fullpath: true,
                block_extract: false,
            })
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn retro_get_system_av_info(out: *mut AvInfo) {
    guard(|f| {
        if !out.is_null() {
            // SAFETY: The caller provides one writable retro_system_av_info.
            unsafe {
                out.write(AvInfo {
                    geometry: f.geometry(),
                    fps: FPS as f64,
                    sample_rate: AUDIO_HZ as f64,
                })
            }
        }
    })
}
macro_rules! setter {
    ($func:ident,$field:ident,$ty:ty) => {
        #[unsafe(no_mangle)]
        extern "C" fn $func(cb: Option<$ty>) {
            guard(|f| f.$field = cb)
        }
    };
}
setter!(retro_set_video_refresh, video, Video);
setter!(retro_set_audio_sample, audio, Audio);
setter!(retro_set_audio_sample_batch, batch, Batch);
setter!(retro_set_input_poll, poll, Poll);
setter!(retro_set_input_state, input, Input);
#[unsafe(no_mangle)]
extern "C" fn retro_set_controller_port_device(port: u32, device: u32) {
    guard(|f| {
        if let Some(p) = f.unplugged.get_mut(port as usize) {
            *p = device == 0;
            if let Some(s) = &mut f.session {
                s.machine.connect_controller(port as usize, device != 0);
            }
            if device == 0 {
                let mut motors = f.motors;
                motors[port as usize] = [0; 2];
                f.set_motors(motors);
            }
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_load_game(game: *const Game) -> bool {
    guard(|f| {
        if game.is_null() {
            return f.load(None);
        }
        // SAFETY: need_fullpath requires a valid, terminated UTF-8 path for this call.
        let path = unsafe { (*game).path };
        if path.is_null() {
            return false;
        }
        let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return false;
        };
        f.load(Some(path.into()))
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_unload_game() {
    guard(|f| {
        f.stop_motors();
        f.release_vulkan();
        f.hardware = false;
        f.session = None;
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_reset() {
    guard(|f| {
        f.stop_motors();
        if let Some(session) = &mut f.session {
            session.pending.clear();
            let result = XboxCore::load_with_saves(
                session.path.as_deref(),
                session.ram,
                session.save.as_deref(),
            )
            .and_then(|mut m| {
                m.set_system_directory(session.system.as_deref())?;
                session.machine.reset(m)
            });
            if let Err(e) = result {
                f.message(3, &format!("reset failed: {e}"))
            }
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_run() {
    guard(Frontend::run)
}
#[unsafe(no_mangle)]
extern "C" fn retro_get_memory_data(id: u32) -> *mut c_void {
    guard(|f| match &mut f.session {
        Some(s) if id == SYSTEM_RAM => Some(s.machine.ram_ptr().cast()),
        _ => None,
    })
    .unwrap_or(null_mut())
}
#[unsafe(no_mangle)]
extern "C" fn retro_get_memory_size(id: u32) -> usize {
    guard(|f| match &f.session {
        Some(s) if id == SYSTEM_RAM => s.machine.ram().len(),
        _ => 0,
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_load_game_special(_: u32, _: *const Game, _: usize) -> bool {
    false
}
#[unsafe(no_mangle)]
extern "C" fn retro_serialize_size() -> usize {
    guard(|f| f.session.as_ref().map_or(0, |s| s.machine.state_capacity()))
}
#[unsafe(no_mangle)]
extern "C" fn retro_serialize(data: *mut c_void, size: usize) -> bool {
    guard(|f| {
        let Some(s) = &f.session else {
            return false;
        };
        if data.is_null() || size != s.machine.state_capacity() {
            return false;
        }
        match s.machine.save_state() {
            Ok(bytes) => {
                // SAFETY: The ABI supplies a writable allocation of size bytes.
                // Initialize all padding so state comparisons are deterministic.
                unsafe {
                    let dst = data.cast::<u8>();
                    dst.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
                    dst.add(bytes.len()).write_bytes(0, size - bytes.len());
                }
                true
            }
            Err(e) => {
                f.message(3, &format!("save state failed: {e}"));
                false
            }
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_unserialize(data: *const c_void, size: usize) -> bool {
    guard(|f| {
        let Some(session) = &mut f.session else {
            return false;
        };
        if data.is_null() || size == 0 || size > session.machine.state_capacity() {
            return false;
        }
        // SAFETY: The frontend keeps the supplied byte buffer readable and
        // separate from live system RAM for the duration of this call.
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
        let previous = session.machine.frames();
        if let Err(e) = session.machine.load_state(bytes) {
            f.message(3, &format!("load state failed: {e}"));
            return false;
        }
        session.pending.clear();
        let restored = session.machine.frames();
        f.stop_motors();
        f.message(
            0,
            &format!("restored frame {restored} over frame {previous}"),
        );
        true
    })
}
#[unsafe(no_mangle)]
extern "C" fn retro_cheat_reset() {}
#[unsafe(no_mangle)]
extern "C" fn retro_cheat_set(_: u32, _: bool, _: *const c_char) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    static MAP: AtomicUsize = AtomicUsize::new(0);
    static POLLS: AtomicUsize = AtomicUsize::new(0);
    static SAMPLES: AtomicUsize = AtomicUsize::new(0);
    static MOTORS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    unsafe extern "C" fn rumble(port: u32, motor: u32, value: u16) -> bool {
        if port != 0 || motor >= 2 {
            return false;
        }
        MOTORS[motor as usize].store(value.into(), SeqCst);
        true
    }
    static BUTTON: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn environment(cmd: u32, data: *mut c_void) -> bool {
        match cmd {
            SET_PIXEL_FORMAT => unsafe { *data.cast::<u32>() == 1 },
            GET_RUMBLE_INTERFACE => {
                // SAFETY: The interface is the exact repr(C) type requested in retro_init.
                unsafe {
                    (*data.cast::<RumbleInterface>()).set_rumble_state = Some(rumble);
                }
                true
            }
            SET_MEMORY_MAPS => {
                // SAFETY: Test receives the exact descriptor sent by Frontend::load.
                let d = unsafe { &*(*data.cast::<MemoryMap>()).descriptors };
                MAP.store(d.ptr as usize, SeqCst);
                true
            }
            SET_SUPPORT_NO_GAME | SET_VARIABLES => true,
            _ => false,
        }
    }
    unsafe extern "C" fn poll() {
        POLLS.fetch_add(1, SeqCst);
    }
    unsafe extern "C" fn input(port: u32, device: u32, _: u32, id: u32) -> i16 {
        i16::from((port, device, id) == (0, 1, 8))
    }
    unsafe extern "C" fn batch(_: *const i16, n: usize) -> usize {
        SAMPLES.fetch_add(n, SeqCst);
        n
    }
    unsafe extern "C" fn video(data: *const c_void, w: u32, h: u32, pitch: usize) {
        if (w, h, pitch) == (640, 480, 2560) && !data.is_null() {
            // SAFETY: XRGB buffer is 640x480. Sample the upper left corner of the A tile.
            let color = unsafe { *data.cast::<u32>().add(352 * 640 + 27) };
            BUTTON.store(color == 0x61f1bb, SeqCst);
        }
    }
    #[test]
    fn guest_audio_survives_short_batch_writes() {
        static CAPTURE: Mutex<Vec<i16>> = Mutex::new(Vec::new());
        unsafe extern "C" fn capture(samples: *const i16, n: usize) -> usize {
            let Ok(mut dst) = CAPTURE.try_lock() else {
                return 0;
            };
            let count = if dst.is_empty() { n / 2 } else { n };
            // SAFETY: Only read pairs offered by this synchronous batch.
            let src = unsafe { std::slice::from_raw_parts(samples, 2 * count) };
            dst.extend_from_slice(src);
            count
        }
        let machine =
            XboxCore::boot(Some(&vektor_core::probe::audio_xbe()), RamSize::Retail).unwrap();
        let mut f = Frontend {
            batch: Some(capture),
            session: Some(Session {
                pending: Vec::new(),
                machine,
                path: None,
                save: None,
                system: None,
                ram: RamSize::Retail,
            }),
            ..Frontend::default()
        };
        f.run();
        assert_eq!(CAPTURE.lock().unwrap().len(), 800);
        f.run();
        let dst = CAPTURE.lock().unwrap();
        assert_eq!(dst.len(), 3200);
        assert_eq!(dst[0], 4096);
        assert_eq!(dst[800], 4096);
        assert_eq!(dst[1801], -8192);
        assert!(dst[2000..].iter().all(|&x| x == 0));
    }
    #[test]
    fn libretro_lifecycle() {
        retro_set_environment(Some(environment));
        retro_init();
        retro_set_input_poll(Some(poll));
        retro_set_input_state(Some(input));
        retro_set_audio_sample_batch(Some(batch));
        retro_set_video_refresh(Some(video));
        assert!(retro_load_game(null()));
        let ptr = retro_get_memory_data(SYSTEM_RAM);
        assert!(!ptr.is_null());
        assert_eq!(ptr as usize, MAP.load(SeqCst));
        assert_eq!(retro_get_memory_size(SYSTEM_RAM), 64 << 20);
        retro_run();
        assert!(BUTTON.load(SeqCst));
        let len = retro_serialize_size();
        assert!(len > (64 << 20));
        assert!(!retro_serialize(null_mut(), len));
        assert!(!retro_unserialize(null(), len));
        let mut bytes = vec![0xa5u8; len];
        assert!(!retro_serialize(bytes.as_mut_ptr().cast(), len - 1));
        assert!(retro_serialize(bytes.as_mut_ptr().cast(), len));
        assert_eq!(bytes.last(), Some(&0));
        retro_reset();
        assert!(retro_unserialize(bytes.as_ptr().cast(), len));
        assert_eq!(retro_get_memory_data(SYSTEM_RAM), ptr);
        assert_eq!(guard(|f| f.session.as_ref().unwrap().machine.frames()), 1);
        bytes[40] ^= 1;
        assert!(!retro_unserialize(bytes.as_ptr().cast(), len));
        assert_eq!(guard(|f| f.session.as_ref().unwrap().machine.frames()), 1);
        let vibrate = || guard(|f| f.set_motors([[456, 123], [0; 2], [0; 2], [0; 2]]));
        let levels = || MOTORS.each_ref().map(|m| m.load(SeqCst));
        vibrate();
        assert_eq!(levels(), [456, 123]);
        retro_reset();
        assert_eq!(levels(), [0; 2]);
        assert_eq!(retro_get_memory_data(SYSTEM_RAM), ptr);
        vibrate();
        retro_set_controller_port_device(0, 0);
        assert_eq!(levels(), [0; 2]);
        retro_run();
        assert!(!BUTTON.load(SeqCst));
        assert_eq!(SAMPLES.load(SeqCst), 1600);
        assert_eq!(POLLS.load(SeqCst), 2);
        vibrate();
        retro_unload_game();
        assert_eq!(levels(), [0; 2]);
        assert_eq!(retro_get_memory_size(SYSTEM_RAM), 0);
        assert!(retro_get_memory_data(SYSTEM_RAM).is_null());
        retro_deinit();
    }
}
