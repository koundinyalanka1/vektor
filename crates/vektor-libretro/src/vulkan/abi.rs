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
            pub format:unsafe extern "system" fn(usize,u32,*mut [u32;3]),
            pub properties:unsafe extern "system" fn(usize,*mut GpuProperties),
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
                        format:std::mem::transmute::<Proc,unsafe extern "system" fn(usize,u32,*mut [u32;3])>(
                            instance(vk.instance,c"vkGetPhysicalDeviceFormatProperties".as_ptr()).ok_or("Vulkan format query unavailable")?),
                        properties:std::mem::transmute::<Proc,unsafe extern "system" fn(usize,*mut GpuProperties)>(
                            instance(vk.instance,c"vkGetPhysicalDeviceProperties".as_ptr()).ok_or("Vulkan device query unavailable")?),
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
    create_pass:c"vkCreateRenderPass"(usize,*const RenderInfo,Allocator,*mut u64)->Status,
    destroy_pass:c"vkDestroyRenderPass"(usize,u64,Allocator),
    create_fb:c"vkCreateFramebuffer"(usize,*const FramebufferInfo,Allocator,*mut u64)->Status,
    destroy_fb:c"vkDestroyFramebuffer"(usize,u64,Allocator),
    create_set_layout:c"vkCreateDescriptorSetLayout"(usize,*const DescriptorLayout,Allocator,*mut u64)->Status,
    destroy_set_layout:c"vkDestroyDescriptorSetLayout"(usize,u64,Allocator),
    create_sets:c"vkCreateDescriptorPool"(usize,*const DescriptorPool,Allocator,*mut u64)->Status,
    destroy_sets:c"vkDestroyDescriptorPool"(usize,u64,Allocator),
    allocate_set:c"vkAllocateDescriptorSets"(usize,*const DescriptorAlloc,*mut u64)->Status,
    update_set:c"vkUpdateDescriptorSets"(usize,u32,*const DescriptorWrite,u32,*const c_void),
    create_layout:c"vkCreatePipelineLayout"(usize,*const LayoutInfo,Allocator,*mut u64)->Status,
    destroy_layout:c"vkDestroyPipelineLayout"(usize,u64,Allocator),
    create_sampler:c"vkCreateSampler"(usize,*const SamplerInfo,Allocator,*mut u64)->Status,
    destroy_sampler:c"vkDestroySampler"(usize,u64,Allocator),
    create_shader:c"vkCreateShaderModule"(usize,*const ShaderInfo,Allocator,*mut u64)->Status,
    destroy_shader:c"vkDestroyShaderModule"(usize,u64,Allocator),
    create_cache:c"vkCreatePipelineCache"(usize,*const CacheInfo,Allocator,*mut u64)->Status,
    destroy_cache:c"vkDestroyPipelineCache"(usize,u64,Allocator),
    cache_data:c"vkGetPipelineCacheData"(usize,u64,*mut usize,*mut c_void)->Status,
    create_graphics:c"vkCreateGraphicsPipelines"(usize,u64,u32,*const GraphicsInfo,Allocator,*mut u64)->Status,
    destroy_graphics:c"vkDestroyPipeline"(usize,u64,Allocator),
    begin_pass:c"vkCmdBeginRenderPass"(usize,*const RenderBegin,u32),
    clear_rects:c"vkCmdClearAttachments"(usize,u32,*const ClearAttachment,u32,*const ClearRect),
    end_pass:c"vkCmdEndRenderPass"(usize),
    bind_vertex:c"vkCmdBindVertexBuffers"(usize,u32,u32,*const u64,*const u64),
    bind_sets:c"vkCmdBindDescriptorSets"(usize,u32,u64,u32,u32,*const u64,u32,*const u32),
    bind_pipeline:c"vkCmdBindPipeline"(usize,u32,u64),
    draw:c"vkCmdDraw"(usize,u32,u32,u32,u32),
    idle:c"vkDeviceWaitIdle"(usize)->Status,
}

// Render pass, pipeline and descriptor declarations. All pointer fields in
// create-info objects are borrowed only for the duration of their C call.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Attachment {
    pub flags: u32,
    pub format: u32,
    pub samples: u32,
    pub load: u32,
    pub store: u32,
    pub stencil_load: u32,
    pub stencil_store: u32,
    pub initial: u32,
    pub final_layout: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct Subpass {
    pub flags: u32,
    pub bind: u32,
    pub inputs: u32,
    pub input: usize,
    pub colors: u32,
    pub color: usize,
    pub resolve: usize,
    pub depth: usize,
    pub preserved: u32,
    pub preserve: usize,
}
#[repr(C)]
pub struct Binding {
    pub binding: u32,
    pub ty: u32,
    pub count: u32,
    pub stages: u32,
    pub samplers: usize,
}
#[repr(C)]
pub struct ClearAttachment {
    pub aspect: u32,
    pub attachment: u32,
    pub color: [f32; 4],
}
#[repr(C)]
pub struct ClearRect {
    pub area: [u32; 4],
    pub layer: u32,
    pub layers: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Stencil {
    pub fail: u32,
    pub pass: u32,
    pub depth_fail: u32,
    pub compare: u32,
    pub compare_mask: u32,
    pub write_mask: u32,
    pub reference: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct ColorBlend {
    pub enable: u32,
    pub src: u32,
    pub dst: u32,
    pub op: u32,
    pub src_alpha: u32,
    pub dst_alpha: u32,
    pub alpha_op: u32,
    pub write: u32,
}
info!(RenderInfo,38,flags:u32,attachments:u32,attachment:usize,subpasses:u32,subpass:usize,dependencies:u32,dependency:usize);
info!(FramebufferInfo,37,flags:u32,pass:u64,attachments:u32,attachment:usize,width:u32,height:u32,layers:u32);
info!(RenderBegin,43,pass:u64,framebuffer:u64,area:[u32;4],values:u32,clear:usize);
info!(DescriptorLayout,32,flags:u32,bindings:u32,binding:usize);
info!(DescriptorPool,33,flags:u32,max_sets:u32,types:u32,sizes:usize);
info!(DescriptorAlloc,34,pool:u64,layouts:u32,layout:usize);
info!(DescriptorWrite,35,set:u64,binding:u32,index:u32,count:u32,ty:u32,image:usize,buffer:usize,texel:usize);
info!(LayoutInfo,30,flags:u32,layouts:u32,layout:usize,ranges:u32,range:usize);
info!(SamplerInfo,31,flags:u32,mag:u32,min:u32,mipmap:u32,u:u32,v:u32,w:u32,bias:f32,anisotropy:u32,max_anisotropy:f32,compare:u32,op:u32,min_lod:f32,max_lod:f32,border:u32,unnormalized:u32);
#[repr(C)]
pub struct ImageBinding {
    pub sampler: u64,
    pub view: u64,
    pub layout: u32,
}
info!(ShaderInfo,16,flags:u32,size:usize,code:usize);
info!(ShaderStage,18,flags:u32,stage:u32,module:u64,name:usize,specialization:usize);
info!(VertexInfo,19,flags:u32,bindings:u32,binding:usize,attributes:u32,attribute:usize);
info!(AssemblyInfo,20,flags:u32,topology:u32,restart:u32);
info!(ViewportInfo,22,flags:u32,viewports:u32,viewport:usize,scissors:u32,scissor:usize);
info!(RasterInfo,23,flags:u32,depth_clamp:u32,discard:u32,polygon:u32,cull:u32,front:u32,bias:u32,constant:f32,clamp:f32,slope:f32,line_width:f32);
info!(SampleInfo,24,flags:u32,samples:u32,shading:u32,min:f32,mask:usize,coverage:u32,one:u32);
info!(DepthInfo,25,flags:u32,test:u32,write:u32,compare:u32,bounds:u32,stencil:u32,front:Stencil,back:Stencil,min:f32,max:f32);
info!(BlendInfo,26,flags:u32,logic:u32,op:u32,attachments:u32,attachment:usize,constants:[f32;4]);
// Fixed VkPhysicalDeviceProperties 1.0 prefix. Leave aligned space
// for the unconsumed limits and sparse properties (824 bytes total on LP64).
#[repr(C, align(8))]
pub struct GpuProperties {
    pub api: u32,
    pub driver: u32,
    pub vendor: u32,
    pub device: u32,
    pub kind: u32,
    pub name: [u8; 256],
    pub uuid: [u8; 16],
    pub remaining: [u8; 732],
}
info!(CacheInfo,17,flags:u32,size:usize,data:usize);
info!(GraphicsInfo,28,flags:u32,stages:u32,stage:usize,vertex:usize,assembly:usize,tessellation:usize,viewport:usize,raster:usize,samples:usize,depth:usize,blend:usize,dynamic:usize,layout:u64,pass:u64,subpass:u32,base:u64,index:i32);
