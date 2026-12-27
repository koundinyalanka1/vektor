//! Libretro Vulkan interface v5 and the Vulkan 1.0 commands used by Vektor.
//! Dispatchable Vulkan handles and the opaque frontend cookie are pointer-sized.
//! Non-dispatchable Vulkan handles occupy 64 bits on every supported ABI.
use std::ffi::{c_char, c_void};

type Proc = unsafe extern "system" fn();
type Load = unsafe extern "system" fn(usize, *const c_char) -> Option<Proc>;
type Notify = unsafe extern "C" fn(usize);
type Index = unsafe extern "C" fn(usize) -> u32;
type Images = unsafe extern "C" fn(usize, *const Presented, u32, *const u64, u32);
type Commands = unsafe extern "C" fn(usize, u32, *const usize);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Interface {
    pub kind: u32,
    pub version: u32,
    pub handle: usize,
    pub instance: usize,
    pub gpu: usize,
    pub device: usize,
    device_proc: Option<Load>,
    instance_proc: Option<Load>,
    pub queue: usize,
    pub family: u32,
    pub set_image: Option<Images>,
    pub get_index: Option<Index>,
    pub index_mask: Option<Index>,
    pub commands: Option<Commands>,
    pub wait: Option<Notify>,
    pub lock: Option<Notify>,
    pub unlock: Option<Notify>,
    signal: Option<unsafe extern "C" fn(usize, u64)>,
}
#[repr(C)]
pub struct Presented {
    pub view: u64,
    pub layout: u32,
    pub info: ViewInfo,
}
#[repr(C)]
#[derive(Default)]
pub struct MemoryProperties {
    pub types: u32,
    pub properties: [[u32; 2]; 32],
    pub heaps: u32,
    pub heap: [[u64; 2]; 16],
}
#[repr(C)]
#[derive(Default)]
pub struct Requirements {
    pub size: u64,
    pub alignment: u64,
    pub types: u32,
}

macro_rules! info {
    ($name:ident, $kind:literal, $($field:ident:$ty:ty),* $(,)?)=>{
        #[repr(C)]
        #[derive(Clone,Copy)]
        pub struct $name {
            pub kind:u32,pub next:usize,$(pub $field:$ty),*
        }
        impl Default for $name {
            fn default()->Self{ Self{kind:$kind,next:0,$($field:Default::default()),*} }
        }
    }
}
info!(BufferInfo,12,flags:u32,size:u64,usage:u32,sharing:u32,count:u32,families:usize);
info!(AllocateInfo,5,size:u64,index:u32);
info!(ImageInfo,14,flags:u32,ty:u32,format:u32,extent:[u32;3],levels:u32,layers:u32,samples:u32,tiling:u32,usage:u32,sharing:u32,count:u32,families:usize,layout:u32);
info!(ViewInfo,15,flags:u32,image:u64,ty:u32,format:u32,components:[u32;4],range:[u32;5]);
info!(PoolInfo,39,flags:u32,family:u32);
info!(CommandInfo,40,pool:u64,level:u32,count:u32);
info!(BeginInfo,42,flags:u32,inherit:usize);
info!(Barrier,45,src_access:u32,dst_access:u32,old:u32,new:u32,src_family:u32,dst_family:u32,image:u64,range:[u32;5]);
#[repr(C)]
pub struct CopyRegion {
    pub offset: u64,
    pub row_length: u32,
    pub image_height: u32,
    pub layers: [u32; 4],
    pub origin: [i32; 3],
    pub extent: [u32; 3],
}

type Status = i32;
type Allocator = *const c_void;
macro_rules! api {
    ($($name:ident : $symbol:literal ($($arg:ty),*) $(-> $ret:ty)?),+ $(,)?)=>{
        pub struct Api {
            pub memory:unsafe extern "system" fn(usize,*mut MemoryProperties),
            $(pub $name:unsafe extern "system" fn($($arg),*) $(->$ret)?),+
        }
        impl Api {
            /// SAFETY: `vk` must come from a live Libretro Vulkan context.
            pub unsafe fn load(vk:&Interface)->Result<Self,&'static str>{
                let instance=vk.instance_proc.ok_or("no vkGetInstanceProcAddr")?;
                let device=vk.device_proc.ok_or("no vkGetDeviceProcAddr")?;
                // SAFETY: these are the Vulkan 1.0 prototype and calling convention
                // for each named command. The table is destroyed with its context.
                unsafe{
                    Ok(Self{
                        memory:std::mem::transmute::<Proc,unsafe extern "system" fn(usize,*mut MemoryProperties)>(
                            instance(vk.instance,c"vkGetPhysicalDeviceMemoryProperties".as_ptr()).ok_or("Vulkan memory query unavailable")?),
                        $($name:std::mem::transmute::<Proc,unsafe extern "system" fn($($arg),*) $(->$ret)?>(
                            device(vk.device,$symbol.as_ptr()).ok_or(stringify!($name))?),)+
                    })
                }
            }
        }
    }
}
api! {
    create_buffer:c"vkCreateBuffer"(usize,*const BufferInfo,Allocator,*mut u64)->Status,
    destroy_buffer:c"vkDestroyBuffer"(usize,u64,Allocator),
    buffer_requirements:c"vkGetBufferMemoryRequirements"(usize,u64,*mut Requirements),
    bind_buffer:c"vkBindBufferMemory"(usize,u64,u64,u64)->Status,
    create_image:c"vkCreateImage"(usize,*const ImageInfo,Allocator,*mut u64)->Status,
    destroy_image:c"vkDestroyImage"(usize,u64,Allocator),
    image_requirements:c"vkGetImageMemoryRequirements"(usize,u64,*mut Requirements),
    bind_image:c"vkBindImageMemory"(usize,u64,u64,u64)->Status,
    create_view:c"vkCreateImageView"(usize,*const ViewInfo,Allocator,*mut u64)->Status,
    destroy_view:c"vkDestroyImageView"(usize,u64,Allocator),
    allocate:c"vkAllocateMemory"(usize,*const AllocateInfo,Allocator,*mut u64)->Status,
    free:c"vkFreeMemory"(usize,u64,Allocator),
    map:c"vkMapMemory"(usize,u64,u64,u64,u32,*mut *mut c_void)->Status,
    unmap:c"vkUnmapMemory"(usize,u64),
    create_pool:c"vkCreateCommandPool"(usize,*const PoolInfo,Allocator,*mut u64)->Status,
    destroy_pool:c"vkDestroyCommandPool"(usize,u64,Allocator),
    allocate_commands:c"vkAllocateCommandBuffers"(usize,*const CommandInfo,*mut usize)->Status,
    reset_pool:c"vkResetCommandPool"(usize,u64,u32)->Status,
    begin:c"vkBeginCommandBuffer"(usize,*const BeginInfo)->Status,
    end:c"vkEndCommandBuffer"(usize)->Status,
    barrier:c"vkCmdPipelineBarrier"(usize,u32,u32,u32,u32,*const c_void,u32,*const c_void,u32,*const Barrier),
    copy:c"vkCmdCopyBufferToImage"(usize,u64,u64,u32,u32,*const CopyRegion),
    idle:c"vkDeviceWaitIdle"(usize)->Status,
}
