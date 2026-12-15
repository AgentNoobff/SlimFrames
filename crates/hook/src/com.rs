//! Raw COM vtable helpers for D3D11, D3D12, D3D11On12, and DXGI.

use std::ffi::{CStr, c_void};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HANDLE, HMODULE, HWND};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::core::{BOOL, GUID, HRESULT, PCWSTR};

pub type DxgiFormat = u32;
pub const DXGI_FORMAT_R10G10B10A2_UNORM: DxgiFormat = 24;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: DxgiFormat = 28;
pub const DXGI_FORMAT_R8G8B8A8_UNORM_SRGB: DxgiFormat = 29;
pub const DXGI_FORMAT_B8G8R8A8_UNORM: DxgiFormat = 87;
pub const DXGI_FORMAT_B8G8R8A8_UNORM_SRGB: DxgiFormat = 91;

pub const D3D_DRIVER_TYPE_HARDWARE: i32 = 1;
pub const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;
pub const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
pub const D3D11_SDK_VERSION: u32 = 7;
pub const D3D11_USAGE_DEFAULT: u32 = 0;
pub const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
pub const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
pub const D3D11_RESOURCE_MISC_SHARED: u32 = 0x2;

pub const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 0x20;
pub const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;

pub const D3D12_COMMAND_LIST_TYPE_DIRECT: i32 = 0;
pub const D3D12_RESOURCE_STATE_PRESENT: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiSampleDesc {
    pub count: u32,
    pub quality: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiRational {
    pub numerator: u32,
    pub denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiModeDesc {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: DxgiRational,
    pub format: DxgiFormat,
    pub scanline_ordering: u32,
    pub scaling: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxgiSwapChainDesc {
    pub buffer_desc: DxgiModeDesc,
    pub sample_desc: DxgiSampleDesc,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub output_window: HWND,
    pub windowed: BOOL,
    pub swap_effect: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiSwapChainDesc1 {
    pub width: u32,
    pub height: u32,
    pub format: DxgiFormat,
    pub stereo: BOOL,
    pub sample_desc: DxgiSampleDesc,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub scaling: u32,
    pub swap_effect: u32,
    pub alpha_mode: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11Texture2dDesc {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub array_size: u32,
    pub format: DxgiFormat,
    pub sample_desc: DxgiSampleDesc,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d12CommandQueueDesc {
    pub r#type: i32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11ResourceFlags {
    pub bind_flags: u32,
    pub misc_flags: u32,
    pub cpu_access_flags: u32,
    pub structure_byte_stride: u32,
}

const _: () = assert!(size_of::<D3d11Texture2dDesc>() == 44);
const _: () = assert!(size_of::<DxgiSwapChainDesc>() == 72);
const _: () = assert!(size_of::<DxgiSwapChainDesc1>() == 48);
const _: () = assert!(size_of::<D3d12CommandQueueDesc>() == 16);
const _: () = assert!(size_of::<D3d11ResourceFlags>() == 16);

pub const IID_ID3D11_DEVICE: GUID = GUID::from_u128(0xdb6f6ddb_ac77_4e88_8253_819df9bbf140);
pub const IID_ID3D11_RESOURCE: GUID = GUID::from_u128(0xdc8e63f3_d12b_4952_b47b_5e45026a862d);
pub const IID_ID3D11_TEXTURE2D: GUID = GUID::from_u128(0x6f15aaf2_d208_4e89_9ab4_489535d34f9c);
pub const IID_ID3D11_ON12_DEVICE: GUID = GUID::from_u128(0x85611e73_70a9_490e_9614_a9e302777904);
pub const IID_ID3D12_DEVICE: GUID = GUID::from_u128(0x189819f1_1db6_4b57_be54_1821339b85f7);
pub const IID_ID3D12_COMMAND_QUEUE: GUID = GUID::from_u128(0x0ec870a6_5d7e_4c22_8cfc_5baae07616ed);
pub const IID_ID3D12_RESOURCE: GUID = GUID::from_u128(0x696442be_a72e_4059_bc79_5b5c98040fad);
pub const IID_IDXGI_RESOURCE: GUID = GUID::from_u128(0x035f3ab4_482e_4e50_b41f_8a7f8bd8960b);
pub const IID_IDXGI_DEVICE: GUID = GUID::from_u128(0x54ec77fa_1377_44e6_8c32_88fd5f44c84c);
pub const IID_IDXGI_SWAP_CHAIN1: GUID = GUID::from_u128(0x790a45f7_0d42_4876_983a_0a55cfe6f4aa);
pub const IID_IDXGI_SWAP_CHAIN3: GUID = GUID::from_u128(0x94d99bdb_f1f8_4ab0_b236_7da0170edab1);
pub const IID_IDXGI_FACTORY2: GUID = GUID::from_u128(0x50c83a1c_e072_4c48_87b0_3630fa36a6d0);
pub const IID_ICORE_WINDOW_INTEROP: GUID = GUID::from_u128(0x45d64a29_a63e_4cb6_b498_5781d298cb4f);

// COM vtable slots verified against Windows SDK 10.0.26100.0 headers.
const SLOT_QUERY_INTERFACE: usize = 0;
const SLOT_ADD_REF: usize = 1;
const SLOT_RELEASE: usize = 2;

const SLOT_D3D11_DEV_CREATE_TEXTURE2D: usize = 5;
const SLOT_D3D11_DEV_GET_IMM_CTX: usize = 40;

const SLOT_D3D11_CTX_COPY_RESOURCE: usize = 47;
const SLOT_D3D11_CTX_RESOLVE_SUBRESOURCE: usize = 57;
const SLOT_D3D11_CTX_FLUSH: usize = 111;

const SLOT_D3D11_TEX2D_GET_DESC: usize = 10;

const SLOT_DXGI_RES_GET_SHARED_HANDLE: usize = 8;
const SLOT_DXGI_DEV_GET_ADAPTER: usize = 7;
const SLOT_DXGI_ADAPTER_GET_DESC: usize = 8;

const SLOT_DXGI_FACTORY2_CREATE_SWAP_CHAIN_FOR_HWND: usize = 15;

const SLOT_SWAP_GET_DEVICE: usize = 7;
pub const SLOT_SWAP_PRESENT: usize = 8;
const SLOT_SWAP_GET_BUFFER: usize = 9;
const SLOT_SWAP_GET_DESC: usize = 12;
pub const SLOT_SWAP_RESIZE_BUFFERS: usize = 13;

const SLOT_SWAP1_GET_DESC1: usize = 18;
const SLOT_SWAP1_GET_HWND: usize = 20;
const SLOT_SWAP1_GET_CORE_WINDOW: usize = 21;
pub const SLOT_SWAP1_PRESENT1: usize = 22;

const SLOT_SWAP3_GET_CURRENT_BACK_BUFFER_INDEX: usize = 36;
pub const SLOT_SWAP3_RESIZE_BUFFERS1: usize = 39;

const SLOT_CORE_WINDOW_INTEROP_GET_HWND: usize = 3;

const SLOT_D3D12_DEV_CREATE_COMMAND_QUEUE: usize = 8;
const SLOT_D3D12_DEV_GET_DEVICE_REMOVED_REASON: usize = 37;

const SLOT_D3D12_QUEUE_GET_DEVICE: usize = 7;
pub const SLOT_D3D12_QUEUE_EXECUTE_COMMAND_LISTS: usize = 10;
const SLOT_D3D12_QUEUE_GET_DESC: usize = 18;

const SLOT_D3D11_ON12_CREATE_WRAPPED_RESOURCE: usize = 3;
const SLOT_D3D11_ON12_RELEASE_WRAPPED_RESOURCES: usize = 4;
const SLOT_D3D11_ON12_ACQUIRE_WRAPPED_RESOURCES: usize = 5;

#[repr(transparent)]
pub struct ComPtr(NonNull<c_void>);

unsafe impl Send for ComPtr {}
unsafe impl Sync for ComPtr {}

impl ComPtr {
    /// Wraps an owning COM pointer that already carries a reference count.
    pub unsafe fn from_raw(ptr: *mut c_void) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Borrows a raw interface pointer temporarily and adds a reference.
    pub unsafe fn add_ref_from_raw(ptr: *mut c_void) -> Option<Self> {
        let non = NonNull::new(ptr)?;
        unsafe {
            let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 = vtbl_fn(ptr, SLOT_ADD_REF);
            add_ref(ptr);
        }
        Some(Self(non))
    }

    pub fn query_interface(&self, iid: &GUID) -> Option<Self> {
        let mut out: *mut c_void = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
                vtbl_fn(self.as_ptr(), SLOT_QUERY_INTERFACE);
            qi(self.as_ptr(), iid, &mut out)
        };
        if hr >= 0 { unsafe { Self::from_raw(out) } } else { None }
    }
}

impl Clone for ComPtr {
    fn clone(&self) -> Self {
        unsafe {
            let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 = vtbl_fn(self.as_ptr(), SLOT_ADD_REF);
            add_ref(self.as_ptr());
        }
        Self(self.0)
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = vtbl_fn(self.as_ptr(), SLOT_RELEASE);
            release(self.as_ptr());
        }
    }
}

pub unsafe fn vtbl_addr(iface: *mut c_void, slot: usize) -> *mut c_void {
    unsafe {
        let vtbl = *(iface as *const *const *mut c_void);
        *vtbl.add(slot)
    }
}

pub unsafe fn vtbl_fn<T: Copy>(iface: *mut c_void, slot: usize) -> T {
    unsafe {
        let addr = vtbl_addr(iface, slot);
        std::mem::transmute_copy(&addr)
    }
}

type FnD3d11CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    i32,
    HMODULE,
    u32,
    *const u32,
    u32,
    u32,
    *mut *mut c_void,
    *mut u32,
    *mut *mut c_void,
) -> HRESULT;

type FnD3d11CreateDeviceAndSwapChain = unsafe extern "system" fn(
    *mut c_void,
    i32,
    HMODULE,
    u32,
    *const u32,
    u32,
    u32,
    *const DxgiSwapChainDesc,
    *mut *mut c_void,
    *mut *mut c_void,
    *mut u32,
    *mut *mut c_void,
) -> HRESULT;

type FnD3d11On12CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const u32,
    u32,
    *const *mut c_void,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
    *mut u32,
) -> HRESULT;

type FnD3d12CreateDevice = unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT;
type FnCreateDxgiFactory1 = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;

fn load_module_cached(cache: &OnceLock<usize>, dll: &str) -> Option<HMODULE> {
    let addr = *cache.get_or_init(|| {
        let name: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe { LoadLibraryW(name.as_ptr() as PCWSTR) };
        h as usize
    });
    if addr == 0 { None } else { Some(addr as HMODULE) }
}

fn d3d11_module() -> Option<HMODULE> {
    static MOD: OnceLock<usize> = OnceLock::new();
    load_module_cached(&MOD, "d3d11.dll")
}

fn d3d12_module() -> Option<HMODULE> {
    static MOD: OnceLock<usize> = OnceLock::new();
    load_module_cached(&MOD, "d3d12.dll")
}

fn dxgi_module() -> Option<HMODULE> {
    static MOD: OnceLock<usize> = OnceLock::new();
    load_module_cached(&MOD, "dxgi.dll")
}

pub fn module_loaded(dll: &str) -> bool {
    let name: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
    !unsafe { GetModuleHandleW(name.as_ptr() as PCWSTR) }.is_null()
}

unsafe fn proc_from(module: HMODULE, name: &CStr) -> Option<*const c_void> {
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }.map(|f| f as *const c_void)
}

pub fn create_d3d11_device() -> Option<(ComPtr, ComPtr)> {
    let m = d3d11_module()?;
    let addr = unsafe { proc_from(m, c"D3D11CreateDevice") }?;
    let func: FnD3d11CreateDevice = unsafe { std::mem::transmute(addr) };
    let mut dev = ptr::null_mut();
    let mut ctx = ptr::null_mut();
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let hr = unsafe {
        func(
            ptr::null_mut(),
            D3D_DRIVER_TYPE_HARDWARE,
            ptr::null_mut(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            levels.as_ptr(),
            levels.len() as u32,
            D3D11_SDK_VERSION,
            &mut dev,
            ptr::null_mut(),
            &mut ctx,
        )
    };
    if hr < 0 {
        return None;
    }
    unsafe { Some((ComPtr::from_raw(dev)?, ComPtr::from_raw(ctx)?)) }
}

pub fn create_dummy_swapchain(hwnd: HWND) -> Option<(ComPtr, ComPtr)> {
    let m = d3d11_module()?;
    let addr = unsafe { proc_from(m, c"D3D11CreateDeviceAndSwapChain") }?;
    let func: FnD3d11CreateDeviceAndSwapChain = unsafe { std::mem::transmute(addr) };
    let mut desc: DxgiSwapChainDesc = unsafe { std::mem::zeroed() };
    desc.buffer_desc.width = 64;
    desc.buffer_desc.height = 64;
    desc.buffer_desc.format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.sample_desc.count = 1;
    desc.buffer_usage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.buffer_count = 1;
    desc.output_window = hwnd;
    desc.windowed = 1;

    let mut swap = ptr::null_mut();
    let mut dev = ptr::null_mut();
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let hr = unsafe {
        func(
            ptr::null_mut(),
            D3D_DRIVER_TYPE_HARDWARE,
            ptr::null_mut(),
            0,
            levels.as_ptr(),
            levels.len() as u32,
            D3D11_SDK_VERSION,
            &desc,
            &mut swap,
            &mut dev,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if hr < 0 {
        return None;
    }
    unsafe { Some((ComPtr::from_raw(swap)?, ComPtr::from_raw(dev)?)) }
}

pub fn create_d3d12_device() -> Option<ComPtr> {
    let m = d3d12_module()?;
    let addr = unsafe { proc_from(m, c"D3D12CreateDevice") }?;
    let func: FnD3d12CreateDevice = unsafe { std::mem::transmute(addr) };
    let mut dev = ptr::null_mut();
    let hr = unsafe { func(ptr::null_mut(), D3D_FEATURE_LEVEL_11_0, &IID_ID3D12_DEVICE, &mut dev) };
    if hr < 0 { None } else { unsafe { ComPtr::from_raw(dev) } }
}

pub fn create_d3d12_command_queue(device: &ComPtr, queue_type: i32) -> Option<ComPtr> {
    let desc = D3d12CommandQueueDesc {
        r#type: queue_type,
        priority: 0,
        flags: 0,
        node_mask: 0,
    };
    let mut queue = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const D3d12CommandQueueDesc,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = vtbl_fn(device.as_ptr(), SLOT_D3D12_DEV_CREATE_COMMAND_QUEUE);
        f(device.as_ptr(), &desc, &IID_ID3D12_COMMAND_QUEUE, &mut queue)
    };
    if hr < 0 { None } else { unsafe { ComPtr::from_raw(queue) } }
}

pub fn create_dxgi_factory2() -> Option<ComPtr> {
    let m = dxgi_module()?;
    let addr = unsafe { proc_from(m, c"CreateDXGIFactory1") }?;
    let func: FnCreateDxgiFactory1 = unsafe { std::mem::transmute(addr) };
    let mut factory = ptr::null_mut();
    let hr = unsafe { func(&IID_IDXGI_FACTORY2, &mut factory) };
    if hr < 0 { None } else { unsafe { ComPtr::from_raw(factory) } }
}

pub fn create_d3d12_swapchain(
    queue: &ComPtr,
    hwnd: HWND,
    width: u32,
    height: u32,
    format: DxgiFormat,
    buffer_count: u32,
) -> Option<ComPtr> {
    let factory = create_dxgi_factory2()?;
    let desc = DxgiSwapChainDesc1 {
        width,
        height,
        format,
        stereo: 0,
        sample_desc: DxgiSampleDesc { count: 1, quality: 0 },
        buffer_usage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        buffer_count,
        scaling: 0,
        swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        alpha_mode: 0,
        flags: 0,
    };
    let mut swap = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            HWND,
            *const DxgiSwapChainDesc1,
            *const c_void,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = vtbl_fn(factory.as_ptr(), SLOT_DXGI_FACTORY2_CREATE_SWAP_CHAIN_FOR_HWND);
        f(factory.as_ptr(), queue.as_ptr(), hwnd, &desc, ptr::null(), ptr::null_mut(), &mut swap)
    };
    if hr < 0 { None } else { unsafe { ComPtr::from_raw(swap) } }
}

pub fn create_dummy_d3d12_swapchain(hwnd: HWND) -> Option<(ComPtr, ComPtr, ComPtr)> {
    let dev = create_d3d12_device()?;
    let queue = create_d3d12_command_queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT)?;
    let swap = create_d3d12_swapchain(&queue, hwnd, 64, 64, DXGI_FORMAT_B8G8R8A8_UNORM, 2)?;
    Some((swap, dev, queue))
}

pub fn d3d11on12_create_device(d3d12_device: &ComPtr, cmd_queue: &ComPtr) -> Option<(ComPtr, ComPtr, ComPtr)> {
    let m = d3d11_module()?;
    let addr = unsafe { proc_from(m, c"D3D11On12CreateDevice") }?;
    let func: FnD3d11On12CreateDevice = unsafe { std::mem::transmute(addr) };
    let q_desc = unsafe { d3d12_queue_desc(cmd_queue.as_ptr()) };
    let node_mask = if q_desc.node_mask.count_ones() == 1 { q_desc.node_mask } else { 0 };
    let mut queue_ptr = cmd_queue.as_ptr();
    let mut dev = ptr::null_mut();
    let mut ctx = ptr::null_mut();
    let hr = unsafe {
        func(
            d3d12_device.as_ptr(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            ptr::null(),
            0,
            &mut queue_ptr,
            1,
            node_mask,
            &mut dev,
            &mut ctx,
            ptr::null_mut(),
        )
    };
    if hr < 0 {
        return None;
    }
    let dev = unsafe { ComPtr::from_raw(dev)? };
    let ctx = unsafe { ComPtr::from_raw(ctx)? };
    let on12 = dev.query_interface(&IID_ID3D11_ON12_DEVICE)?;
    Some((dev, ctx, on12))
}

pub fn d3d11on12_wrap_backbuffer(on12: &ComPtr, backbuffer12: &ComPtr) -> Option<ComPtr> {
    let flags = D3d11ResourceFlags::default();
    let mut res11 = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const D3d11ResourceFlags,
            u32,
            u32,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = vtbl_fn(on12.as_ptr(), SLOT_D3D11_ON12_CREATE_WRAPPED_RESOURCE);
        f(
            on12.as_ptr(),
            backbuffer12.as_ptr(),
            &flags,
            D3D12_RESOURCE_STATE_PRESENT,
            D3D12_RESOURCE_STATE_PRESENT,
            &IID_ID3D11_RESOURCE,
            &mut res11,
        )
    };
    if hr < 0 { None } else { unsafe { ComPtr::from_raw(res11) } }
}

pub fn d3d11on12_acquire(on12: &ComPtr, resource11: &ComPtr) {
    let ptr = resource11.as_ptr();
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const *mut c_void, u32) =
            vtbl_fn(on12.as_ptr(), SLOT_D3D11_ON12_ACQUIRE_WRAPPED_RESOURCES);
        f(on12.as_ptr(), &ptr, 1);
    }
}

pub fn d3d11on12_release(on12: &ComPtr, resource11: &ComPtr) {
    let ptr = resource11.as_ptr();
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const *mut c_void, u32) =
            vtbl_fn(on12.as_ptr(), SLOT_D3D11_ON12_RELEASE_WRAPPED_RESOURCES);
        f(on12.as_ptr(), &ptr, 1);
    }
}

pub unsafe fn d3d12_queue_desc(queue: *mut c_void) -> D3d12CommandQueueDesc {
    let mut desc = D3d12CommandQueueDesc::default();
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut D3d12CommandQueueDesc) -> *mut D3d12CommandQueueDesc =
            vtbl_fn(queue, SLOT_D3D12_QUEUE_GET_DESC);
        let _ = f(queue, &mut desc);
    }
    desc
}

pub unsafe fn d3d12_queue_device(queue: *mut c_void) -> Option<ComPtr> {
    let mut dev = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
            vtbl_fn(queue, SLOT_D3D12_QUEUE_GET_DEVICE);
        f(queue, &IID_ID3D12_DEVICE, &mut dev)
    };
    if hr >= 0 { unsafe { ComPtr::from_raw(dev) } } else { None }
}

pub fn d3d12_device_removed_reason(device: &ComPtr) -> HRESULT {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            vtbl_fn(device.as_ptr(), SLOT_D3D12_DEV_GET_DEVICE_REMOVED_REASON);
        f(device.as_ptr())
    }
}

pub fn create_shared_texture(device: &ComPtr, width: u32, height: u32, format: DxgiFormat) -> Option<(ComPtr, HANDLE)> {
    let desc = D3d11Texture2dDesc {
        width,
        height,
        mip_levels: 1,
        array_size: 1,
        format,
        sample_desc: DxgiSampleDesc { count: 1, quality: 0 },
        usage: D3D11_USAGE_DEFAULT,
        bind_flags: D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
        cpu_access_flags: 0,
        misc_flags: D3D11_RESOURCE_MISC_SHARED,
    };
    let mut tex = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const D3d11Texture2dDesc, *const c_void, *mut *mut c_void) -> HRESULT =
            vtbl_fn(device.as_ptr(), SLOT_D3D11_DEV_CREATE_TEXTURE2D);
        f(device.as_ptr(), &desc, ptr::null(), &mut tex)
    };
    if hr < 0 {
        return None;
    }
    let tex = unsafe { ComPtr::from_raw(tex)? };
    let res = tex.query_interface(&IID_IDXGI_RESOURCE)?;
    let mut handle: HANDLE = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut HANDLE) -> HRESULT =
            vtbl_fn(res.as_ptr(), SLOT_DXGI_RES_GET_SHARED_HANDLE);
        f(res.as_ptr(), &mut handle)
    };
    if hr < 0 || handle.is_null() {
        return None;
    }
    Some((tex, handle))
}

pub fn device_immediate_context(device: &ComPtr) -> Option<ComPtr> {
    let mut ctx = ptr::null_mut();
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) =
            vtbl_fn(device.as_ptr(), SLOT_D3D11_DEV_GET_IMM_CTX);
        f(device.as_ptr(), &mut ctx);
        ComPtr::from_raw(ctx)
    }
}

pub fn ctx_copy_resource(ctx: &ComPtr, dst: &ComPtr, src: &ComPtr) {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) =
            vtbl_fn(ctx.as_ptr(), SLOT_D3D11_CTX_COPY_RESOURCE);
        f(ctx.as_ptr(), dst.as_ptr(), src.as_ptr());
    }
}

pub fn ctx_resolve_subresource(ctx: &ComPtr, dst: &ComPtr, src: &ComPtr, format: DxgiFormat) {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u32, DxgiFormat) =
            vtbl_fn(ctx.as_ptr(), SLOT_D3D11_CTX_RESOLVE_SUBRESOURCE);
        f(ctx.as_ptr(), dst.as_ptr(), 0, src.as_ptr(), 0, format);
    }
}

pub fn ctx_flush(ctx: &ComPtr) {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void) = vtbl_fn(ctx.as_ptr(), SLOT_D3D11_CTX_FLUSH);
        f(ctx.as_ptr());
    }
}

pub fn tex_desc(tex: &ComPtr) -> D3d11Texture2dDesc {
    let mut desc = D3d11Texture2dDesc::default();
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc) =
            vtbl_fn(tex.as_ptr(), SLOT_D3D11_TEX2D_GET_DESC);
        f(tex.as_ptr(), &mut desc);
    }
    desc
}

pub fn d3d11_device_adapter_luid(device: &ComPtr) -> (u32, i32) {
    let Some(dxgi_dev) = device.query_interface(&IID_IDXGI_DEVICE) else {
        return (0, 0);
    };
    let mut adapter_raw = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            vtbl_fn(dxgi_dev.as_ptr(), SLOT_DXGI_DEV_GET_ADAPTER);
        f(dxgi_dev.as_ptr(), &mut adapter_raw)
    };
    let Some(adapter) = (if hr >= 0 { unsafe { ComPtr::from_raw(adapter_raw) } } else { None }) else {
        return (0, 0);
    };
    let mut desc = [0u64; 38];
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut u8) -> HRESULT =
            vtbl_fn(adapter.as_ptr(), SLOT_DXGI_ADAPTER_GET_DESC);
        f(adapter.as_ptr(), desc.as_mut_ptr().cast::<u8>())
    };
    if hr < 0 {
        return (0, 0);
    }
    let bytes = unsafe { std::slice::from_raw_parts(desc.as_ptr().cast::<u8>(), 304) };
    let low = u32::from_ne_bytes(bytes[296..300].try_into().unwrap());
    let high = i32::from_ne_bytes(bytes[300..304].try_into().unwrap());
    (low, high)
}

pub unsafe fn swapchain_device_iid(swapchain: *mut c_void, iid: &GUID) -> Option<ComPtr> {
    let mut dev = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
            vtbl_fn(swapchain, SLOT_SWAP_GET_DEVICE);
        f(swapchain, iid, &mut dev)
    };
    if hr >= 0 { unsafe { ComPtr::from_raw(dev) } } else { None }
}

pub unsafe fn swapchain_backbuffer_at(swapchain: *mut c_void, index: u32, iid: &GUID) -> Option<ComPtr> {
    let mut buf = ptr::null_mut();
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT =
            vtbl_fn(swapchain, SLOT_SWAP_GET_BUFFER);
        f(swapchain, index, iid, &mut buf)
    };
    if hr >= 0 { unsafe { ComPtr::from_raw(buf) } } else { None }
}

pub unsafe fn swapchain_backbuffer(swapchain: *mut c_void) -> Option<ComPtr> {
    unsafe { swapchain_backbuffer_at(swapchain, 0, &IID_ID3D11_TEXTURE2D) }
}

pub unsafe fn swapchain_desc1(swapchain: *mut c_void) -> Option<DxgiSwapChainDesc1> {
    if let Some(sc1) = unsafe { ComPtr::add_ref_from_raw(swapchain) }.and_then(|s| s.query_interface(&IID_IDXGI_SWAP_CHAIN1)) {
        let mut desc1 = DxgiSwapChainDesc1::default();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut DxgiSwapChainDesc1) -> HRESULT =
                vtbl_fn(sc1.as_ptr(), SLOT_SWAP1_GET_DESC1);
            f(sc1.as_ptr(), &mut desc1)
        };
        if hr >= 0 {
            return Some(desc1);
        }
    }
    let mut desc: DxgiSwapChainDesc = unsafe { std::mem::zeroed() };
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut DxgiSwapChainDesc) -> HRESULT =
            vtbl_fn(swapchain, SLOT_SWAP_GET_DESC);
        f(swapchain, &mut desc)
    };
    if hr >= 0 {
        Some(DxgiSwapChainDesc1 {
            width: desc.buffer_desc.width,
            height: desc.buffer_desc.height,
            format: desc.buffer_desc.format,
            stereo: 0,
            sample_desc: desc.sample_desc,
            buffer_usage: desc.buffer_usage,
            buffer_count: desc.buffer_count,
            scaling: 0,
            swap_effect: desc.swap_effect,
            alpha_mode: 0,
            flags: desc.flags,
        })
    } else {
        None
    }
}

pub unsafe fn swapchain3_current_backbuffer_index(swapchain: *mut c_void) -> Option<u32> {
    let sc3 = unsafe { ComPtr::add_ref_from_raw(swapchain) }?.query_interface(&IID_IDXGI_SWAP_CHAIN3)?;
    let idx = unsafe {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            vtbl_fn(sc3.as_ptr(), SLOT_SWAP3_GET_CURRENT_BACK_BUFFER_INDEX);
        f(sc3.as_ptr())
    };
    Some(idx)
}

pub unsafe fn swapchain_hwnd_info(swapchain: *mut c_void) -> Option<(HWND, bool)> {
    let sc1 = unsafe { ComPtr::add_ref_from_raw(swapchain) }.and_then(|s| s.query_interface(&IID_IDXGI_SWAP_CHAIN1));
    if let Some(sc1) = &sc1 {
        let mut hwnd: HWND = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT =
                vtbl_fn(sc1.as_ptr(), SLOT_SWAP1_GET_HWND);
            f(sc1.as_ptr(), &mut hwnd)
        };
        if hr >= 0 && !hwnd.is_null() {
            return Some((hwnd, false));
        }
    }
    let mut desc: DxgiSwapChainDesc = unsafe { std::mem::zeroed() };
    let hr: HRESULT = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut DxgiSwapChainDesc) -> HRESULT =
            vtbl_fn(swapchain, SLOT_SWAP_GET_DESC);
        f(swapchain, &mut desc)
    };
    if hr >= 0 && !desc.output_window.is_null() {
        return Some((desc.output_window, false));
    }
    if let Some(sc1) = sc1 {
        let mut interop = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
                vtbl_fn(sc1.as_ptr(), SLOT_SWAP1_GET_CORE_WINDOW);
            f(sc1.as_ptr(), &IID_ICORE_WINDOW_INTEROP, &mut interop)
        };
        if hr >= 0
            && let Some(interop) = (unsafe { ComPtr::from_raw(interop) })
        {
            let mut hwnd: HWND = ptr::null_mut();
            let hr_hwnd: HRESULT = unsafe {
                let f: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT =
                    vtbl_fn(interop.as_ptr(), SLOT_CORE_WINDOW_INTEROP_GET_HWND);
                f(interop.as_ptr(), &mut hwnd)
            };
            if hr_hwnd >= 0 && !hwnd.is_null() {
                return Some((hwnd, true));
            }
        }
    }
    None
}

#[cfg(test)]
pub mod test_d3d12 {
    use super::*;
    use windows_sys::Win32::Foundation::RECT;

    pub const D3D12_COMMAND_LIST_TYPE_COPY: i32 = 3;
    pub const D3D12_RESOURCE_STATE_RENDER_TARGET: u32 = 0x4;

    const IID_ID3D12_COMMAND_ALLOCATOR: GUID = GUID::from_u128(0x6102dee4_af59_4b09_b999_b44d73f09b24);
    const IID_ID3D12_DESCRIPTOR_HEAP: GUID = GUID::from_u128(0x8efb471d_616c_4f49_90f7_127bb763fa51);
    const IID_ID3D12_FENCE: GUID = GUID::from_u128(0x0a753dcf_c4d8_4b91_adf6_be5a60d95a76);
    const IID_ID3D12_GRAPHICS_COMMAND_LIST: GUID = GUID::from_u128(0x5b160d0f_ac1b_4185_8ba8_b3ae42a5a455);
    const IID_ID3D11_DEVICE_CONST: GUID = IID_ID3D11_DEVICE;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DescriptorHeapDesc {
        pub heap_type: i32,
        pub num_descriptors: u32,
        pub flags: u32,
        pub node_mask: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct CpuDescriptorHandle {
        pub ptr: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct ResourceTransitionBarrier {
        pub resource: *mut c_void,
        pub subresource: u32,
        pub state_before: u32,
        pub state_after: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct ResourceBarrier {
        pub barrier_type: i32,
        pub flags: u32,
        pub transition: ResourceTransitionBarrier,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct MappedSubresource {
        pub data: *mut c_void,
        pub row_pitch: u32,
        pub depth_pitch: u32,
    }

    const _: () = assert!(size_of::<DescriptorHeapDesc>() == 16);
    const _: () = assert!(size_of::<CpuDescriptorHandle>() == 8);
    const _: () = assert!(size_of::<ResourceBarrier>() == 32);

    pub fn create_command_allocator(device: &ComPtr) -> Option<ComPtr> {
        let mut out = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> HRESULT =
                vtbl_fn(device.as_ptr(), 9);
            f(device.as_ptr(), D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12_COMMAND_ALLOCATOR, &mut out)
        };
        if hr >= 0 { unsafe { ComPtr::from_raw(out) } } else { None }
    }

    pub fn create_command_list(device: &ComPtr, alloc: &ComPtr) -> Option<ComPtr> {
        let mut out = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                u32,
                i32,
                *mut c_void,
                *mut c_void,
                *const GUID,
                *mut *mut c_void,
            ) -> HRESULT = vtbl_fn(device.as_ptr(), 12);
            f(
                device.as_ptr(),
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                alloc.as_ptr(),
                ptr::null_mut(),
                &IID_ID3D12_GRAPHICS_COMMAND_LIST,
                &mut out,
            )
        };
        if hr >= 0 { unsafe { ComPtr::from_raw(out) } } else { None }
    }

    pub fn create_rtv_heap(device: &ComPtr, num: u32) -> Option<ComPtr> {
        let desc = DescriptorHeapDesc {
            heap_type: 2, // D3D12_DESCRIPTOR_HEAP_TYPE_RTV
            num_descriptors: num,
            flags: 0,
            node_mask: 0,
        };
        let mut out = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *const DescriptorHeapDesc, *const GUID, *mut *mut c_void) -> HRESULT =
                vtbl_fn(device.as_ptr(), 14);
            f(device.as_ptr(), &desc, &IID_ID3D12_DESCRIPTOR_HEAP, &mut out)
        };
        if hr >= 0 { unsafe { ComPtr::from_raw(out) } } else { None }
    }

    pub fn rtv_increment(device: &ComPtr) -> usize {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, i32) -> u32 = vtbl_fn(device.as_ptr(), 15);
            f(device.as_ptr(), 2) as usize
        }
    }

    pub fn heap_cpu_start(heap: &ComPtr) -> CpuDescriptorHandle {
        let mut h = CpuDescriptorHandle::default();
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut CpuDescriptorHandle) -> *mut CpuDescriptorHandle =
                vtbl_fn(heap.as_ptr(), 9);
            let _ = f(heap.as_ptr(), &mut h);
        }
        h
    }

    pub fn create_rtv(device: &ComPtr, res: &ComPtr, dst: CpuDescriptorHandle) {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, CpuDescriptorHandle) =
                vtbl_fn(device.as_ptr(), 20);
            f(device.as_ptr(), res.as_ptr(), ptr::null(), dst);
        }
    }

    pub fn create_fence(device: &ComPtr) -> Option<ComPtr> {
        let mut out = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, u64, u32, *const GUID, *mut *mut c_void) -> HRESULT =
                vtbl_fn(device.as_ptr(), 36);
            f(device.as_ptr(), 0, 0, &IID_ID3D12_FENCE, &mut out)
        };
        if hr >= 0 { unsafe { ComPtr::from_raw(out) } } else { None }
    }

    pub fn reset_alloc(alloc: &ComPtr) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> HRESULT = vtbl_fn(alloc.as_ptr(), 8);
            f(alloc.as_ptr())
        }
    }

    pub fn reset_cmd_list(list: &ComPtr, alloc: &ComPtr) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
                vtbl_fn(list.as_ptr(), 10);
            f(list.as_ptr(), alloc.as_ptr(), ptr::null_mut())
        }
    }

    pub fn close_cmd_list(list: &ComPtr) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> HRESULT = vtbl_fn(list.as_ptr(), 9);
            f(list.as_ptr())
        }
    }

    pub fn transition(list: &ComPtr, res: &ComPtr, before: u32, after: u32) {
        let barrier = ResourceBarrier {
            barrier_type: 0,
            flags: 0,
            transition: ResourceTransitionBarrier {
                resource: res.as_ptr(),
                subresource: 0xFFFF_FFFF,
                state_before: before,
                state_after: after,
            },
        };
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, u32, *const ResourceBarrier) =
                vtbl_fn(list.as_ptr(), 26);
            f(list.as_ptr(), 1, &barrier);
        }
    }

    pub fn clear_rtv(list: &ComPtr, rtv: CpuDescriptorHandle, rgba: [f32; 4], rect: Option<&RECT>) {
        let (count, ptr) = match rect {
            Some(r) => (1, r as *const RECT),
            None => (0, ptr::null()),
        };
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, CpuDescriptorHandle, *const f32, u32, *const RECT) =
                vtbl_fn(list.as_ptr(), 48);
            f(list.as_ptr(), rtv, rgba.as_ptr(), count, ptr);
        }
    }

    pub fn queue_execute(queue: &ComPtr, lists: &[*mut c_void]) {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) =
                vtbl_fn(queue.as_ptr(), SLOT_D3D12_QUEUE_EXECUTE_COMMAND_LISTS);
            f(queue.as_ptr(), lists.len() as u32, lists.as_ptr());
        }
    }

    pub fn queue_signal(queue: &ComPtr, fence: &ComPtr, value: u64) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> HRESULT =
                vtbl_fn(queue.as_ptr(), 14);
            f(queue.as_ptr(), fence.as_ptr(), value)
        }
    }

    pub fn fence_wait(fence: &ComPtr, value: u64, event: HANDLE) {
        unsafe {
            let completed: unsafe extern "system" fn(*mut c_void) -> u64 = vtbl_fn(fence.as_ptr(), 8);
            if completed(fence.as_ptr()) < value {
                let set_ev: unsafe extern "system" fn(*mut c_void, u64, HANDLE) -> HRESULT =
                    vtbl_fn(fence.as_ptr(), 9);
                let _ = set_ev(fence.as_ptr(), value, event);
                windows_sys::Win32::System::Threading::WaitForSingleObject(event, 5000);
            }
        }
    }

    pub fn d3d11_read_shared_pixels(dev11: &ComPtr, ctx11: &ComPtr, handle: HANDLE, width: u32, height: u32, format: DxgiFormat) -> Option<Vec<u8>> {
        let _ = IID_ID3D11_DEVICE_CONST;
        let mut shared = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let open: unsafe extern "system" fn(*mut c_void, HANDLE, *const GUID, *mut *mut c_void) -> HRESULT =
                vtbl_fn(dev11.as_ptr(), 28); // ID3D11Device::OpenSharedResource
            open(dev11.as_ptr(), handle, &IID_ID3D11_TEXTURE2D, &mut shared)
        };
        if hr < 0 {
            return None;
        }
        let shared = unsafe { ComPtr::from_raw(shared)? };
        let desc = D3d11Texture2dDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format,
            sample_desc: DxgiSampleDesc { count: 1, quality: 0 },
            usage: 3, // D3D11_USAGE_STAGING
            bind_flags: 0,
            cpu_access_flags: 0x20000, // D3D11_CPU_ACCESS_READ
            misc_flags: 0,
        };
        let mut staging = ptr::null_mut();
        let hr: HRESULT = unsafe {
            let create: unsafe extern "system" fn(*mut c_void, *const D3d11Texture2dDesc, *const c_void, *mut *mut c_void) -> HRESULT =
                vtbl_fn(dev11.as_ptr(), SLOT_D3D11_DEV_CREATE_TEXTURE2D);
            create(dev11.as_ptr(), &desc, ptr::null(), &mut staging)
        };
        if hr < 0 {
            return None;
        }
        let staging = unsafe { ComPtr::from_raw(staging)? };
        ctx_copy_resource(ctx11, &staging, &shared);
        ctx_flush(ctx11);

        let mut mapped = MappedSubresource::default();
        let hr: HRESULT = unsafe {
            let map: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *mut MappedSubresource) -> HRESULT =
                vtbl_fn(ctx11.as_ptr(), 14); // ID3D11DeviceContext::Map
            map(ctx11.as_ptr(), staging.as_ptr(), 0, 1, 0, &mut mapped)
        };
        if hr < 0 || mapped.data.is_null() {
            return None;
        }
        let row_bytes = width as usize * 4;
        let mut out = vec![0u8; row_bytes * height as usize];
        for y in 0..height as usize {
            unsafe {
                let src = mapped.data.cast::<u8>().add(y * mapped.row_pitch as usize);
                ptr::copy_nonoverlapping(src, out.as_mut_ptr().add(y * row_bytes), row_bytes);
            }
        }
        unsafe {
            let unmap: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) = vtbl_fn(ctx11.as_ptr(), 15);
            unmap(ctx11.as_ptr(), staging.as_ptr(), 0);
        }
        Some(out)
    }
}
