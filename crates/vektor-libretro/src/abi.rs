//! Libretro API v1 declarations. Field order and widths follow libretro.h.
use std::ffi::{c_char, c_void};
pub type Environment = unsafe extern "C" fn(u32, *mut c_void) -> bool;
pub type Video = unsafe extern "C" fn(*const c_void, u32, u32, usize);
pub type Audio = unsafe extern "C" fn(i16, i16);
pub type Batch = unsafe extern "C" fn(*const i16, usize) -> usize;
pub type Rumble = unsafe extern "C" fn(u32, u32, u16) -> bool;
#[repr(C)]
#[derive(Default)]
pub struct RumbleInterface {
    pub set_rumble_state: Option<Rumble>,
}
pub type Poll = unsafe extern "C" fn();
pub type Input = unsafe extern "C" fn(u32, u32, u32, u32) -> i16;
pub type Log = unsafe extern "C" fn(i32, *const c_char, ...);

pub const GET_SYSTEM_DIRECTORY: u32 = 9;
pub const SET_PIXEL_FORMAT: u32 = 10;
pub const GET_VARIABLE: u32 = 15;
pub const SET_VARIABLES: u32 = 16;
pub const GET_VARIABLE_UPDATE: u32 = 17;
pub const SET_SUPPORT_NO_GAME: u32 = 18;
pub const GET_SAVE_DIRECTORY: u32 = 31;
pub const GET_RUMBLE_INTERFACE: u32 = 23;
pub const GET_LOG_INTERFACE: u32 = 27;
pub const SET_MEMORY_MAPS: u32 = 36 | 0x10000;
pub const SET_GEOMETRY: u32 = 37;
pub const SYSTEM_RAM: u32 = 2;

#[repr(C)]
pub struct SystemInfo {
    pub name: *const c_char,
    pub version: *const c_char,
    pub extensions: *const c_char,
    pub need_fullpath: bool,
    pub block_extract: bool,
}
#[repr(C)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub aspect: f32,
}
#[repr(C)]
pub struct AvInfo {
    pub geometry: Geometry,
    pub fps: f64,
    pub sample_rate: f64,
}
#[repr(C)]
pub struct Game {
    pub path: *const c_char,
    pub data: *const c_void,
    pub size: usize,
    pub meta: *const c_char,
}
#[repr(C)]
pub struct Variable {
    pub key: *const c_char,
    pub value: *const c_char,
}
#[repr(C)]
pub struct Descriptor {
    pub flags: u64,
    pub ptr: *mut c_void,
    pub offset: usize,
    pub start: usize,
    pub select: usize,
    pub disconnect: usize,
    pub len: usize,
    pub addrspace: *const c_char,
}
#[repr(C)]
pub struct MemoryMap {
    pub descriptors: *const Descriptor,
    pub count: u32,
}
