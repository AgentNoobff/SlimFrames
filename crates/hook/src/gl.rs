//! OpenGL swapchain hooks supporting both WGL_NV_DX_interop2 zero-copy and Triple-PBO readback.

mod transfer;

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Mutex, OnceLock};

use hook_ipc::{FrameKind, GlBackend, HookApi, RING_SLOTS, shm_slot_bytes, to_wide_null};
use minhook::MinHook;
use windows_sys::Win32::Foundation::{HANDLE, HMODULE, RECT};
use windows_sys::Win32::Graphics::Gdi::{HDC, WindowFromDC};
use windows_sys::Win32::Graphics::OpenGL::{HGLRC, wglGetCurrentContext, wglGetCurrentDC, wglGetProcAddress, wglMakeCurrent};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows_sys::core::BOOL;

use crate::com::{
    ComPtr, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, create_d3d11_device,
    create_shared_texture, ctx_flush,
};
use crate::ipc::{ControlSession, FrameGate, ResizeDebouncer, ShmRing, SizeAction, current_session, qpc_now_ns};

const GL_COLOR_BUFFER_BIT: u32 = 0x0000_4000;
const GL_NEAREST: u32 = 0x2600;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_RGBA8: u32 = 0x8058;
const GL_RGBA: u32 = 0x1908;
const GL_BGRA: u32 = 0x80E1;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_FRONT: u32 = 0x0404;
const GL_BACK: u32 = 0x0405;
const GL_READ_BUFFER: u32 = 0x0C02;
const GL_DRAW_BUFFER: u32 = 0x0C01;
const GL_DOUBLEBUFFER: u32 = 0x0C32;
const GL_TEXTURE_BINDING_2D: u32 = 0x8069;
const GL_SCISSOR_TEST: u32 = 0x0C11;
const GL_FRAMEBUFFER_SRGB: u32 = 0x8DB9;
const GL_COLOR_WRITEMASK: u32 = 0x0C23;
const GL_PACK_ROW_LENGTH: u32 = 0x0D02;
const GL_PACK_SKIP_ROWS: u32 = 0x0D03;
const GL_PACK_SKIP_PIXELS: u32 = 0x0D04;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_PIXEL_PACK_BUFFER: u32 = 0x88EB;
const GL_PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const GL_STREAM_READ: u32 = 0x88E1;
const GL_MAP_READ_BIT: u32 = 0x0001;
const GL_SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
const GL_ALREADY_SIGNALED: u32 = 0x911A;
const GL_CONDITION_SATISFIED: u32 = 0x911C;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const GL_READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_SAMPLES: u32 = 0x80A9;
const WGL_ACCESS_WRITE_DISCARD_NV: u32 = 0x0002;
const WGL_SWAP_MAIN_PLANE: u32 = 0x0000_0001;

type FnSwapBuffers = unsafe extern "system" fn(HDC) -> BOOL;
type FnWglSwapLayerBuffers = unsafe extern "system" fn(HDC, u32) -> BOOL;
type FnWglDeleteContext = unsafe extern "system" fn(HGLRC) -> BOOL;

static ORIG_SWAP_BUFFERS: OnceLock<usize> = OnceLock::new();
static ORIG_WGL_SWAP_BUFFERS: OnceLock<usize> = OnceLock::new();
static ORIG_WGL_SWAP_LAYER_BUFFERS: OnceLock<usize> = OnceLock::new();
static ORIG_WGL_DELETE_CONTEXT: OnceLock<usize> = OnceLock::new();
static GL_HOOKED: OnceLock<()> = OnceLock::new();
static GL_INSTALL_LOCK: Mutex<()> = Mutex::new(());
static STATE: Mutex<Option<GlHookState>> = Mutex::new(None);

thread_local! {
    static SWAP_DEPTH: Cell<u32> = const { Cell::new(0) };
}

struct GlProcs {
    gen_buffers: unsafe extern "system" fn(i32, *mut u32),
    delete_buffers: unsafe extern "system" fn(i32, *const u32),
    bind_buffer: unsafe extern "system" fn(u32, u32),
    storage: unsafe extern "system" fn(u32, u32, i32, i32),
    attach_buffer: unsafe extern "system" fn(u32, u32, u32, u32),
    wait_sync: unsafe extern "system" fn(*mut c_void, u32, u64),
    gl_get_integerv: unsafe extern "system" fn(u32, *mut i32),
    gl_get_booleanv: unsafe extern "system" fn(u32, *mut u8),
    gl_is_enabled: unsafe extern "system" fn(u32) -> u8,
    gl_enable: unsafe extern "system" fn(u32),
    gl_disable: unsafe extern "system" fn(u32),
    gl_color_mask: unsafe extern "system" fn(u8, u8, u8, u8),
    gl_read_buffer: unsafe extern "system" fn(u32),
    gl_draw_buffer: unsafe extern "system" fn(u32),
    gl_read_pixels: unsafe extern "system" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
    gl_pixel_storei: unsafe extern "system" fn(u32, i32),
    gl_gen_textures: unsafe extern "system" fn(i32, *mut u32),
    gl_delete_textures: unsafe extern "system" fn(i32, *const u32),
    gl_bind_texture: unsafe extern "system" fn(u32, u32),
    gl_tex_image_2d: unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
    gl_get_error: unsafe extern "system" fn() -> u32,
    gl_gen_framebuffers: unsafe extern "system" fn(i32, *mut u32),
    gl_delete_framebuffers: unsafe extern "system" fn(i32, *const u32),
    gl_bind_framebuffer: unsafe extern "system" fn(u32, u32),
    gl_framebuffer_texture_2d: unsafe extern "system" fn(u32, u32, u32, u32, i32),
    gl_check_framebuffer_status: unsafe extern "system" fn(u32) -> u32,
    gl_blit_framebuffer: unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32),
    gl_gen_buffers: unsafe extern "system" fn(i32, *mut u32),
    gl_delete_buffers: unsafe extern "system" fn(i32, *const u32),
    gl_bind_buffer: unsafe extern "system" fn(u32, u32),
    gl_buffer_data: unsafe extern "system" fn(u32, isize, *const c_void, u32),
    gl_map_buffer_range: unsafe extern "system" fn(u32, isize, isize, u32) -> *mut c_void,
    gl_unmap_buffer: unsafe extern "system" fn(u32) -> u8,
    gl_fence_sync: unsafe extern "system" fn(u32, u32) -> *mut c_void,
    gl_client_wait_sync: unsafe extern "system" fn(*mut c_void, u32, u64) -> u32,
    gl_delete_sync: unsafe extern "system" fn(*mut c_void),
    wgl_dx_set_share_handle: Option<unsafe extern "system" fn(*mut c_void, HANDLE) -> BOOL>,
    wgl_dx_open_device: Option<unsafe extern "system" fn(*mut c_void) -> HANDLE>,
    wgl_dx_close_device: Option<unsafe extern "system" fn(HANDLE) -> BOOL>,
    wgl_dx_register_object: Option<unsafe extern "system" fn(HANDLE, *mut c_void, u32, u32, u32) -> HANDLE>,
    wgl_dx_unregister_object: Option<unsafe extern "system" fn(HANDLE, HANDLE) -> BOOL>,
    wgl_dx_lock_objects: Option<unsafe extern "system" fn(HANDLE, i32, *mut HANDLE) -> BOOL>,
    wgl_dx_unlock_objects: Option<unsafe extern "system" fn(HANDLE, i32, *mut HANDLE) -> BOOL>,
}

unsafe impl Send for GlProcs {}
unsafe impl Sync for GlProcs {}

fn valid_wgl_ptr(p: usize) -> bool {
    !matches!(p, 0 | 1 | 2 | 3 | usize::MAX)
}

unsafe fn load_gl_sym(gl_mod: HMODULE, name: &CStr) -> Option<*const c_void> {
    let p = unsafe { wglGetProcAddress(name.as_ptr().cast()) }.map(|f| f as usize).unwrap_or(0);
    if valid_wgl_ptr(p) {
        return Some(p as *const c_void);
    }
    unsafe { GetProcAddress(gl_mod, name.as_ptr().cast()) }.map(|f| f as *const c_void)
}

impl GlProcs {
    fn load() -> Option<Self> {
        let gl_w = to_wide_null("opengl32.dll");
        let gl_mod = unsafe { GetModuleHandleW(gl_w.as_ptr()) };
        if gl_mod.is_null() {
            return None;
        }
        macro_rules! req {
            ($name:expr) => {{
                let addr = unsafe { load_gl_sym(gl_mod, $name) }?;
                unsafe { std::mem::transmute_copy(&addr) }
            }};
        }
        macro_rules! opt {
            ($name:expr) => {{
                unsafe { load_gl_sym(gl_mod, $name) }.map(|addr| unsafe { std::mem::transmute_copy(&addr) })
            }};
        }
        Some(Self {
            gen_buffers: req!(c"glGenRenderbuffers"),
            delete_buffers: req!(c"glDeleteRenderbuffers"),
            bind_buffer: req!(c"glBindRenderbuffer"),
            storage: req!(c"glRenderbufferStorage"),
            attach_buffer: req!(c"glFramebufferRenderbuffer"),
            wait_sync: req!(c"glWaitSync"),
            gl_get_integerv: req!(c"glGetIntegerv"),
            gl_get_booleanv: req!(c"glGetBooleanv"),
            gl_is_enabled: req!(c"glIsEnabled"),
            gl_enable: req!(c"glEnable"),
            gl_disable: req!(c"glDisable"),
            gl_color_mask: req!(c"glColorMask"),
            gl_read_buffer: req!(c"glReadBuffer"),
            gl_draw_buffer: req!(c"glDrawBuffer"),
            gl_read_pixels: req!(c"glReadPixels"),
            gl_pixel_storei: req!(c"glPixelStorei"),
            gl_gen_textures: req!(c"glGenTextures"),
            gl_delete_textures: req!(c"glDeleteTextures"),
            gl_bind_texture: req!(c"glBindTexture"),
            gl_tex_image_2d: req!(c"glTexImage2D"),
            gl_get_error: req!(c"glGetError"),
            gl_gen_framebuffers: req!(c"glGenFramebuffers"),
            gl_delete_framebuffers: req!(c"glDeleteFramebuffers"),
            gl_bind_framebuffer: req!(c"glBindFramebuffer"),
            gl_framebuffer_texture_2d: req!(c"glFramebufferTexture2D"),
            gl_check_framebuffer_status: req!(c"glCheckFramebufferStatus"),
            gl_blit_framebuffer: req!(c"glBlitFramebuffer"),
            gl_gen_buffers: req!(c"glGenBuffers"),
            gl_delete_buffers: req!(c"glDeleteBuffers"),
            gl_bind_buffer: req!(c"glBindBuffer"),
            gl_buffer_data: req!(c"glBufferData"),
            gl_map_buffer_range: req!(c"glMapBufferRange"),
            gl_unmap_buffer: req!(c"glUnmapBuffer"),
            gl_fence_sync: req!(c"glFenceSync"),
            gl_client_wait_sync: req!(c"glClientWaitSync"),
            gl_delete_sync: req!(c"glDeleteSync"),
            wgl_dx_set_share_handle: opt!(c"wglDXSetResourceShareHandleNV"),
            wgl_dx_open_device: opt!(c"wglDXOpenDeviceNV"),
            wgl_dx_close_device: opt!(c"wglDXCloseDeviceNV"),
            wgl_dx_register_object: opt!(c"wglDXRegisterObjectNV"),
            wgl_dx_unregister_object: opt!(c"wglDXUnregisterObjectNV"),
            wgl_dx_lock_objects: opt!(c"wglDXLockObjectsNV"),
            wgl_dx_unlock_objects: opt!(c"wglDXUnlockObjectsNV"),
        })
    }

    fn has_interop(&self) -> bool {
        self.wgl_dx_open_device.is_some()
            && self.wgl_dx_close_device.is_some()
            && self.wgl_dx_register_object.is_some()
            && self.wgl_dx_unregister_object.is_some()
            && self.wgl_dx_lock_objects.is_some()
            && self.wgl_dx_unlock_objects.is_some()
    }
}

struct GlStateGuard<'a> {
    procs: &'a GlProcs,
    read_fbo: i32,
    draw_fbo: i32,
    read_buf: i32,
    draw_buf: i32,
    tex_2d: i32,
    scissor: u8,
    srgb: u8,
    color_mask: [u8; 4],
    pbo_saved: Option<(i32, i32, i32, i32, i32)>,
}

impl<'a> GlStateGuard<'a> {
    unsafe fn enter(procs: &'a GlProcs, with_pbo: bool) -> Self {
        let mut read_fbo = 0;
        let mut draw_fbo = 0;
        let mut read_buf = GL_BACK as i32;
        let mut draw_buf = GL_BACK as i32;
        let mut tex_2d = 0;
        let mut color_mask = [1u8; 4];
        unsafe {
            (procs.gl_get_integerv)(GL_READ_FRAMEBUFFER_BINDING, &mut read_fbo);
            (procs.gl_get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut draw_fbo);
            (procs.gl_get_integerv)(GL_READ_BUFFER, &mut read_buf);
            (procs.gl_get_integerv)(GL_DRAW_BUFFER, &mut draw_buf);
            (procs.gl_get_integerv)(GL_TEXTURE_BINDING_2D, &mut tex_2d);
            (procs.gl_get_booleanv)(GL_COLOR_WRITEMASK, color_mask.as_mut_ptr());
        }
        let scissor = unsafe { (procs.gl_is_enabled)(GL_SCISSOR_TEST) };
        let srgb = unsafe { (procs.gl_is_enabled)(GL_FRAMEBUFFER_SRGB) };
        if scissor != 0 {
            unsafe { (procs.gl_disable)(GL_SCISSOR_TEST) };
        }
        if srgb != 0 {
            unsafe { (procs.gl_disable)(GL_FRAMEBUFFER_SRGB) };
        }
        unsafe { (procs.gl_color_mask)(1, 1, 1, 1) };

        let pbo_saved = with_pbo.then(|| {
            let mut pbo_bind = 0;
            let mut align = 4;
            let mut row_len = 0;
            let mut skip_rows = 0;
            let mut skip_pixels = 0;
            unsafe {
                (procs.gl_get_integerv)(GL_PIXEL_PACK_BUFFER_BINDING, &mut pbo_bind);
                (procs.gl_get_integerv)(GL_PACK_ALIGNMENT, &mut align);
                (procs.gl_get_integerv)(GL_PACK_ROW_LENGTH, &mut row_len);
                (procs.gl_get_integerv)(GL_PACK_SKIP_ROWS, &mut skip_rows);
                (procs.gl_get_integerv)(GL_PACK_SKIP_PIXELS, &mut skip_pixels);
                (procs.gl_pixel_storei)(GL_PACK_ALIGNMENT, 4);
                (procs.gl_pixel_storei)(GL_PACK_ROW_LENGTH, 0);
                (procs.gl_pixel_storei)(GL_PACK_SKIP_ROWS, 0);
                (procs.gl_pixel_storei)(GL_PACK_SKIP_PIXELS, 0);
            }
            (pbo_bind, align, row_len, skip_rows, skip_pixels)
        });

        Self { procs, read_fbo, draw_fbo, read_buf, draw_buf, tex_2d, scissor, srgb, color_mask, pbo_saved }
    }
}

impl Drop for GlStateGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            if let Some((pbo, align, row_len, skip_rows, skip_pixels)) = self.pbo_saved {
                (self.procs.gl_bind_buffer)(GL_PIXEL_PACK_BUFFER, pbo.max(0) as u32);
                (self.procs.gl_pixel_storei)(GL_PACK_ALIGNMENT, align);
                (self.procs.gl_pixel_storei)(GL_PACK_ROW_LENGTH, row_len);
                (self.procs.gl_pixel_storei)(GL_PACK_SKIP_ROWS, skip_rows);
                (self.procs.gl_pixel_storei)(GL_PACK_SKIP_PIXELS, skip_pixels);
            }
            (self.procs.gl_bind_texture)(GL_TEXTURE_2D, self.tex_2d.max(0) as u32);
            (self.procs.gl_bind_framebuffer)(GL_READ_FRAMEBUFFER, self.read_fbo.max(0) as u32);
            (self.procs.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.draw_fbo.max(0) as u32);
            (self.procs.gl_read_buffer)(self.read_buf.max(0) as u32);
            (self.procs.gl_draw_buffer)(self.draw_buf.max(0) as u32);
            (self.procs.gl_color_mask)(self.color_mask[0], self.color_mask[1], self.color_mask[2], self.color_mask[3]);
            if self.srgb != 0 {
                (self.procs.gl_enable)(GL_FRAMEBUFFER_SRGB);
            }
            if self.scissor != 0 {
                (self.procs.gl_enable)(GL_SCISSOR_TEST);
            }
            let _ = (self.procs.gl_get_error)();
        }
    }
}

struct InteropSlot {
    _d3d_tex: ComPtr,
    shared_handle: u64,
    gl_tex: u32,
    reg_handle: HANDLE,
    fbo: u32,
}

struct InteropRing {
    _device: ComPtr,
    context: ComPtr,
    gl_device: HANDLE,
    slots: Vec<InteropSlot>,
    handles: [u64; RING_SLOTS],
    adapter_luid: (u32, i32),
    dxgi_format: u32,
    width: u32,
    height: u32,
    cursor: usize,
}

unsafe impl Send for InteropRing {}

impl InteropRing {
    fn new(procs: &GlProcs, width: u32, height: u32) -> Option<Self> {
        if !procs.has_interop() {
            return None;
        }
        let open_dev = procs.wgl_dx_open_device?;
        let register = procs.wgl_dx_register_object?;
        let lock = procs.wgl_dx_lock_objects?;
        let unlock = procs.wgl_dx_unlock_objects?;

        let (device, context) = create_d3d11_device()?;
        let gl_device = unsafe { open_dev(device.as_ptr()) };
        if gl_device.is_null() {
            return None;
        }

        for fmt in [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM] {
            if let Some(ring) = Self::build_slots(procs, &device, &context, gl_device, width, height, fmt, register, lock, unlock) {
                return Some(ring);
            }
        }
        unsafe {
            if let Some(close_dev) = procs.wgl_dx_close_device {
                close_dev(gl_device);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn build_slots(
        procs: &GlProcs,
        device: &ComPtr,
        context: &ComPtr,
        gl_device: HANDLE,
        width: u32,
        height: u32,
        fmt: u32,
        register: unsafe extern "system" fn(HANDLE, *mut c_void, u32, u32, u32) -> HANDLE,
        lock: unsafe extern "system" fn(HANDLE, i32, *mut HANDLE) -> BOOL,
        unlock: unsafe extern "system" fn(HANDLE, i32, *mut HANDLE) -> BOOL,
    ) -> Option<Self> {
        let mut slots = Vec::with_capacity(RING_SLOTS);
        let mut handles = [0u64; RING_SLOTS];
        let _guard = unsafe { GlStateGuard::enter(procs, false) };

        for slot_handle in &mut handles {
            let Some((tex, raw_handle)) = create_shared_texture(device, width, height, fmt as _) else {
                Self::destroy_slots(procs, gl_device, &mut slots, true);
                return None;
            };
            if let Some(set_share) = procs.wgl_dx_set_share_handle {
                let _ = unsafe { set_share(tex.as_ptr(), raw_handle) };
            }
            let mut gl_tex = 0u32;
            let mut fbo = 0u32;
            unsafe {
                (procs.gl_gen_textures)(1, &mut gl_tex);
                (procs.gl_gen_framebuffers)(1, &mut fbo);
            }
            let reg_handle = unsafe { register(gl_device, tex.as_ptr(), gl_tex, GL_TEXTURE_2D, WGL_ACCESS_WRITE_DISCARD_NV) };
            if reg_handle.is_null() {
                unsafe {
                    (procs.gl_delete_framebuffers)(1, &fbo);
                    (procs.gl_delete_textures)(1, &gl_tex);
                }
                Self::destroy_slots(procs, gl_device, &mut slots, true);
                return None;
            }
            let mut obj = reg_handle;
            if unsafe { lock(gl_device, 1, &mut obj) } == 0 {
                unsafe {
                    if let Some(unreg) = procs.wgl_dx_unregister_object {
                        unreg(gl_device, reg_handle);
                    }
                    (procs.gl_delete_framebuffers)(1, &fbo);
                    (procs.gl_delete_textures)(1, &gl_tex);
                }
                Self::destroy_slots(procs, gl_device, &mut slots, true);
                return None;
            }
            unsafe {
                (procs.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, fbo);
                (procs.gl_framebuffer_texture_2d)(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, gl_tex, 0);
            }
            let status = unsafe { (procs.gl_check_framebuffer_status)(GL_DRAW_FRAMEBUFFER) };
            unsafe { unlock(gl_device, 1, &mut obj) };
            if status != GL_FRAMEBUFFER_COMPLETE {
                unsafe {
                    if let Some(unreg) = procs.wgl_dx_unregister_object {
                        unreg(gl_device, reg_handle);
                    }
                    (procs.gl_delete_framebuffers)(1, &fbo);
                    (procs.gl_delete_textures)(1, &gl_tex);
                }
                Self::destroy_slots(procs, gl_device, &mut slots, true);
                return None;
            }
            *slot_handle = raw_handle as usize as u64;
            slots.push(InteropSlot {
                _d3d_tex: tex,
                shared_handle: *slot_handle,
                gl_tex,
                reg_handle,
                fbo,
            });
        }
        Some(Self {
            _device: device.clone(),
            context: context.clone(),
            gl_device,
            slots,
            handles,
            adapter_luid: crate::com::d3d11_device_adapter_luid(device),
            dxgi_format: fmt,
            width,
            height,
            cursor: 0,
        })
    }

    fn destroy_slots(procs: &GlProcs, gl_device: HANDLE, slots: &mut Vec<InteropSlot>, gl_current: bool) {
        for slot in slots.drain(..) {
            unsafe {
                if let Some(unreg) = procs.wgl_dx_unregister_object {
                    let _ = unreg(gl_device, slot.reg_handle);
                }
                if gl_current {
                    (procs.gl_delete_framebuffers)(1, &slot.fbo);
                    (procs.gl_delete_textures)(1, &slot.gl_tex);
                }
            }
            let _ = slot.shared_handle;
        }
    }

    fn capture(&mut self, procs: &GlProcs, session: &ControlSession, source_fbo: u32, now_ns: u64) -> bool {
        let Some(slot_idx) = session.ctrl().try_acquire_write(self.cursor) else {
            return false;
        };
        self.cursor = (slot_idx + 1) % RING_SLOTS;
        let lock = procs.wgl_dx_lock_objects.unwrap();
        let unlock = procs.wgl_dx_unlock_objects.unwrap();
        let mut obj = self.slots[slot_idx].reg_handle;

        let ok = {
            let _guard = unsafe { GlStateGuard::enter(procs, false) };
            if unsafe { lock(self.gl_device, 1, &mut obj) } == 0 {
                false
            } else {
                unsafe {
                    (procs.gl_bind_framebuffer)(GL_READ_FRAMEBUFFER, source_fbo);
                    (procs.gl_read_buffer)(GL_COLOR_ATTACHMENT0);
                    (procs.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.slots[slot_idx].fbo);
                    (procs.gl_draw_buffer)(GL_COLOR_ATTACHMENT0);
                    (procs.gl_blit_framebuffer)(
                        0,
                        0,
                        self.width as i32,
                        self.height as i32,
                        0,
                        self.height as i32,
                        self.width as i32,
                        0,
                        GL_COLOR_BUFFER_BIT,
                        GL_NEAREST,
                    );
                }
                unsafe { unlock(self.gl_device, 1, &mut obj) != 0 }
            }
        };
        if !ok {
            session.ctrl().cancel_write(slot_idx);
            return false;
        }
        ctx_flush(&self.context);
        session.ctrl().publish_written(slot_idx, now_ns);
        session.signal_frame();
        true
    }

    fn destroy(mut self, procs: &GlProcs, gl_current: bool) {
        Self::destroy_slots(procs, self.gl_device, &mut self.slots, gl_current);
        unsafe {
            if let Some(close_dev) = procs.wgl_dx_close_device {
                let _ = close_dev(self.gl_device);
            }
        }
    }
}

fn transfer_size(session: &ControlSession, source: (u32, u32), samples: i32) -> (u32, u32) {
    let h = session.ctrl().transfer_height.load(std::sync::atomic::Ordering::Acquire);
    // A multisample resolve cannot also change dimensions.
    if samples != 0 || h < 2 || h >= source.1 { return source; }
    (((source.0 as u64 * h as u64 / source.1 as u64) as u32 & !1).max(2), h)
}

const PBO_COUNT: usize = 3;

struct PboRing {
    pbos: [u32; PBO_COUNT],
    fences: [*mut c_void; PBO_COUNT],
    pts: [u64; PBO_COUNT],
    pending: [bool; PBO_COUNT],
    oldest: usize,
    next_issue: usize,
    resolve_fbo: u32,
    resolve_tex: u32,
    shm: ShmRing,
    shm_cursor: usize,
    width: u32,
    height: u32,
    byte_len: usize,
    source: (u32, u32),
    resolve: bool,
}

unsafe impl Send for PboRing {}

impl PboRing {
    fn new(procs: &GlProcs, session: &ControlSession, generation: u32, width: u32, height: u32) -> Option<Self> {
        let _guard = unsafe { GlStateGuard::enter(procs, true) };
        let mut samples = 0;
        unsafe {
            (procs.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, 0);
            (procs.gl_get_integerv)(GL_SAMPLES, &mut samples);
        }
        let source = (width, height);
        let (width, height) = transfer_size(session, source, samples);
        let byte_len = shm_slot_bytes(width, height)?;
        let shm = session.create_shm_ring(generation, width, height)?;
        let mut pbos = [0u32; PBO_COUNT];
        unsafe {
            (procs.gl_gen_buffers)(PBO_COUNT as i32, pbos.as_mut_ptr());
            for &pbo in &pbos {
                (procs.gl_bind_buffer)(GL_PIXEL_PACK_BUFFER, pbo);
                (procs.gl_buffer_data)(GL_PIXEL_PACK_BUFFER, byte_len as isize, ptr::null(), GL_STREAM_READ);
            }
        }
        Some(Self {
            pbos,
            fences: [ptr::null_mut(); PBO_COUNT],
            pts: [0; PBO_COUNT],
            pending: [false; PBO_COUNT],
            oldest: 0,
            next_issue: 0,
            resolve_fbo: 0,
            resolve_tex: 0,
            shm,
            shm_cursor: 0,
            width,
            height,
            byte_len,
            source,
            resolve: samples > 0 || source != (width, height),
        })
    }

    fn drain_ready(&mut self, procs: &GlProcs, session: &ControlSession) {
        // Polling a fence alone needs no GL state changes. Drain all finished
        // fences, but map/copy only the latest completed picture.
        let mut ready = None;
        for _ in 0..PBO_COUNT {
            let idx = self.oldest;
            if !self.pending[idx] { break; }
            let fence = self.fences[idx];
            let status = unsafe { (procs.gl_client_wait_sync)(fence, 0, 0) };
            if status != GL_ALREADY_SIGNALED && status != GL_CONDITION_SATISFIED { break; }
            unsafe { (procs.gl_delete_sync)(fence) };
            self.fences[idx] = ptr::null_mut();
            self.pending[idx] = false;
            self.oldest = (idx + 1) % PBO_COUNT;
            ready = Some(idx);
        }
        let Some(idx) = ready else { return };
        let Some(slot) = session.ctrl().try_acquire_write(self.shm_cursor) else { return };
        self.shm_cursor = (slot + 1) % RING_SLOTS;
        unsafe {
            let mut previous = 0;
            (procs.gl_get_integerv)(GL_PIXEL_PACK_BUFFER_BINDING, &mut previous);
            (procs.gl_bind_buffer)(GL_PIXEL_PACK_BUFFER, self.pbos[idx]);
            let ptr = (procs.gl_map_buffer_range)(GL_PIXEL_PACK_BUFFER, 0, self.byte_len as isize, GL_MAP_READ_BIT);
            let ok = !ptr.is_null() && {
                ptr::copy_nonoverlapping(ptr.cast::<u8>(), self.shm.slot_slice_mut(slot).as_mut_ptr(), self.byte_len);
                (procs.gl_unmap_buffer)(GL_PIXEL_PACK_BUFFER) != 0
            };
            (procs.gl_bind_buffer)(GL_PIXEL_PACK_BUFFER, previous as u32);
            if ok {
                session.ctrl().publish_written(slot, self.pts[idx]);
                session.signal_frame();
            } else {
                session.ctrl().cancel_write(slot);
            }
        }
    }

    fn ensure_resolve(&mut self, procs: &GlProcs) {
        if self.resolve_fbo != 0 {
            return;
        }
        unsafe {
            (procs.gl_gen_textures)(1, &mut self.resolve_tex);
            (procs.gl_bind_texture)(GL_TEXTURE_2D, self.resolve_tex);
            (procs.gl_tex_image_2d)(GL_TEXTURE_2D, 0, GL_RGBA8 as i32, self.width as i32, self.height as i32, 0, GL_RGBA, GL_UNSIGNED_BYTE, ptr::null());
            (procs.gl_gen_framebuffers)(1, &mut self.resolve_fbo);
            (procs.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.resolve_fbo);
            (procs.gl_framebuffer_texture_2d)(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, self.resolve_tex, 0);
        }
    }

    fn capture(&mut self, procs: &GlProcs, session: &ControlSession, read_buf: u32, now_ns: u64, issue_new: bool) -> bool {
        self.drain_ready(procs, session);
        if !issue_new || self.pending[self.next_issue] {
            return false;
        }
        let idx = self.next_issue;
        let _guard = unsafe { GlStateGuard::enter(procs, true) };
        if self.resolve {
            self.ensure_resolve(procs);
            unsafe {
                (procs.gl_bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
                (procs.gl_read_buffer)(read_buf);
                (procs.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.resolve_fbo);
                (procs.gl_draw_buffer)(GL_COLOR_ATTACHMENT0);
                (procs.gl_blit_framebuffer)(
                    0,
                    0,
                    self.source.0 as i32,
                    self.source.1 as i32,
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    GL_COLOR_BUFFER_BIT,
                    GL_NEAREST,
                );
                (procs.gl_bind_framebuffer)(GL_READ_FRAMEBUFFER, self.resolve_fbo);
                (procs.gl_read_buffer)(GL_COLOR_ATTACHMENT0);
            }
        } else {
            unsafe {
                (procs.gl_bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
                (procs.gl_read_buffer)(read_buf);
            }
        }
        unsafe {
            (procs.gl_bind_buffer)(GL_PIXEL_PACK_BUFFER, self.pbos[idx]);
            (procs.gl_read_pixels)(0, 0, self.width as i32, self.height as i32, GL_BGRA, GL_UNSIGNED_BYTE, ptr::null_mut());
        }
        let fence = unsafe { (procs.gl_fence_sync)(GL_SYNC_GPU_COMMANDS_COMPLETE, 0) };
        if fence.is_null() {
            return false;
        }
        self.fences[idx] = fence;
        self.pts[idx] = now_ns;
        self.pending[idx] = true;
        self.next_issue = (idx + 1) % PBO_COUNT;
        true
    }

    fn destroy(mut self, procs: &GlProcs, gl_current: bool) {
        if gl_current {
            unsafe {
                for i in 0..PBO_COUNT {
                    if !self.fences[i].is_null() {
                        (procs.gl_delete_sync)(self.fences[i]);
                    }
                }
                (procs.gl_delete_buffers)(PBO_COUNT as i32, self.pbos.as_ptr());
                if self.resolve_fbo != 0 {
                    (procs.gl_delete_framebuffers)(1, &self.resolve_fbo);
                }
                if self.resolve_tex != 0 {
                    (procs.gl_delete_textures)(1, &self.resolve_tex);
                }
            }
        }
        let _ = &mut self.shm;
    }
}

enum GlRing {
    Interop(transfer::Transfer),
    Pbo(PboRing),
}

struct GlHookState {
    procs: GlProcs,
    captured_hglrc: usize,
    last_hdc: usize,
    session_nonce: u64,
    backend_pref: GlBackend,
    debouncer: ResizeDebouncer,
    gate: FrameGate,
    ring: Option<GlRing>,
    retiring: Option<std::thread::JoinHandle<()>>,
    interop_failed: bool,
    retry_ns: u64,
    read_buf: u32,
}

unsafe impl Send for GlHookState {}

impl GlHookState {
    fn destroy_ring(&mut self, gl_current: bool) {
        match self.ring.take() {
            Some(GlRing::Interop(r)) => self.retiring = Some(r.retire(&self.procs, gl_current)),
            Some(GlRing::Pbo(r)) => r.destroy(&self.procs, gl_current),
            None => {}
        }
    }

    fn build_ring(&mut self, session: &std::sync::Arc<ControlSession>, w: u32, h: u32, pref: GlBackend) -> bool {
        self.destroy_ring(true);
        // Never join a running worker from a present callback. A new topology
        // cannot be published until the old context has stopped writing.
        if self.retiring.as_ref().is_some_and(|t| !t.is_finished()) { return false; }
        self.retiring = None;
        if pref != GlBackend::Pbo && !self.interop_failed {
            if let Some(worker) = transfer::Transfer::new(&self.procs, session.clone(), (w, h)) {
                self.ring = Some(GlRing::Interop(worker));
                return true;
            }
            self.interop_failed = true;
        }
        let generation = session.next_generation();
        let Some(pbo) = PboRing::new(&self.procs, session, generation, w, h) else {
            self.retry_ns = qpc_now_ns() + 1_000_000_000;
            return false;
        };
        session.publish_topology(generation, FrameKind::ShmemBgra, HookApi::OpenGlPbo, pbo.width, pbo.height,
            DXGI_FORMAT_B8G8R8A8_UNORM as u32, true, (0, 0), &[0; RING_SLOTS]);
        self.ring = Some(GlRing::Pbo(pbo));
        true
    }
}

fn on_swap(hdc: HDC) {
    let Some(session) = current_session() else { return };
    let target = session.target_hwnd();
    let hwnd = unsafe { WindowFromDC(hdc) };
    if hwnd.is_null() {
        return;
    }
    if target != 0 && hwnd as usize as u64 != target {
        return;
    }
    session.ctrl().swap_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if !session.is_host_active() {
        return;
    }
    let hglrc = unsafe { wglGetCurrentContext() };
    if hglrc.is_null() {
        return;
    }
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return;
    }
    let (w, h) = ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32);
    if w < 2 || h < 2 {
        return;
    }

    let now_ns = qpc_now_ns();
    let interval_ns = session.interval_ns();
    let pref = session.gl_backend();

    let Ok(mut guard) = STATE.try_lock() else { return };
    if let Some(st) = guard.as_mut()
        && st.captured_hglrc != hglrc as usize
    {
        st.destroy_ring(false);
        st.captured_hglrc = 0;
        st.read_buf = 0;
        st.interop_failed = false;
        st.debouncer.reset();
    }
    if guard.is_none() {
        let Some(procs) = GlProcs::load() else { return };
        *guard = Some(GlHookState {
            procs,
            captured_hglrc: hglrc as usize,
            last_hdc: hdc as usize,
            session_nonce: 0,
            backend_pref: pref,
            debouncer: ResizeDebouncer::new(),
            gate: FrameGate::new(),
            ring: None,
            retiring: None,
            interop_failed: false,
            retry_ns: 0,
            read_buf: 0,
        });
    }
    let st = guard.as_mut().unwrap();
    if st.captured_hglrc == 0 {
        st.captured_hglrc = hglrc as usize;
    }
    st.last_hdc = hdc as usize;

    if st.session_nonce != session.nonce || st.backend_pref != pref {
        st.destroy_ring(true);
        st.interop_failed = false;
        st.session_nonce = session.nonce;
        st.backend_pref = pref;
        st.retry_ns = 0;
    }
    if now_ns < st.retry_ns { return; }
    if matches!(&st.ring, Some(GlRing::Interop(r)) if r.failed()) {
        st.interop_failed = true;
        st.destroy_ring(true);
    }
    match st.debouncer.check((w, h), now_ns) {
        SizeAction::Skip => return,
        SizeAction::Ready if st.ring.is_some() => {}
        _ => {
            if !st.build_ring(&session, w, h, pref) { return; }
            st.debouncer.commit((w, h));
            st.gate = FrameGate::new();
        }
    }
    let wait_next = st.gate.should_wait_next(now_ns, interval_ns);
    if wait_next && matches!(st.ring, Some(GlRing::Interop(_))) { return; }
    if st.read_buf == 0 {
        let mut dbl = 0;
        unsafe { (st.procs.gl_get_booleanv)(GL_DOUBLEBUFFER, &mut dbl) };
        st.read_buf = if dbl != 0 { GL_BACK } else { GL_FRONT };
    }
    let captured = match st.ring.as_mut() {
        Some(GlRing::Interop(r)) => r.capture(&st.procs, st.read_buf, now_ns),
        Some(GlRing::Pbo(r)) => r.capture(&st.procs, &session, st.read_buf, now_ns, !wait_next),
        None => false,
    };
    if captured {
        st.gate.mark_captured(now_ns, interval_ns);
    }
}

struct SwapGuard(bool);

impl SwapGuard {
    fn enter(hdc: HDC) -> Self {
        let depth = SWAP_DEPTH.with(|d| {
            let v = d.get();
            d.set(v + 1);
            v
        });
        if depth == 0 {
            on_swap(hdc);
        }
        Self(true)
    }
}

impl Drop for SwapGuard {
    fn drop(&mut self) {
        if self.0 {
            SWAP_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
}

unsafe extern "system" fn detour_swap_buffers(hdc: HDC) -> BOOL {
    let _guard = SwapGuard::enter(hdc);
    let orig: FnSwapBuffers = unsafe { std::mem::transmute(*ORIG_SWAP_BUFFERS.get().unwrap()) };
    unsafe { orig(hdc) }
}

unsafe extern "system" fn detour_wgl_swap_buffers(hdc: HDC) -> BOOL {
    let _guard = SwapGuard::enter(hdc);
    let orig: FnSwapBuffers = unsafe { std::mem::transmute(*ORIG_WGL_SWAP_BUFFERS.get().unwrap()) };
    unsafe { orig(hdc) }
}

unsafe extern "system" fn detour_wgl_swap_layer_buffers(hdc: HDC, planes: u32) -> BOOL {
    let _guard = if planes & WGL_SWAP_MAIN_PLANE != 0 { Some(SwapGuard::enter(hdc)) } else { None };
    let orig: FnWglSwapLayerBuffers = unsafe { std::mem::transmute(*ORIG_WGL_SWAP_LAYER_BUFFERS.get().unwrap()) };
    unsafe { orig(hdc, planes) }
}

unsafe extern "system" fn detour_wgl_delete_context(hglrc: HGLRC) -> BOOL {
    {
        let mut guard = STATE.lock().unwrap();
        if let Some(st) = guard.as_mut()
            && !hglrc.is_null()
            && st.captured_hglrc == hglrc as usize
        {
            let cur_ctx = unsafe { wglGetCurrentContext() };
            let cur_dc = unsafe { wglGetCurrentDC() };
            let switched = if cur_ctx != hglrc && st.last_hdc != 0 {
                unsafe { wglMakeCurrent(st.last_hdc as HDC, hglrc) != 0 }
            } else {
                false
            };
            st.destroy_ring(switched || cur_ctx == hglrc);
            if switched {
                unsafe {
                    let _ = wglMakeCurrent(cur_dc, cur_ctx);
                }
            }
            st.captured_hglrc = 0;
            st.read_buf = 0;
            st.interop_failed = false;
            st.debouncer.reset();
        }
    }
    let orig: FnWglDeleteContext = unsafe { std::mem::transmute(*ORIG_WGL_DELETE_CONTEXT.get().unwrap()) };
    unsafe { orig(hglrc) }
}

pub fn try_install_hooks() -> bool {
    let _lock = GL_INSTALL_LOCK.lock().unwrap();
    if GL_HOOKED.get().is_some() {
        return true;
    }
    let opengl_w = to_wide_null("opengl32.dll");
    let gdi_w = to_wide_null("gdi32.dll");
    let gl_mod = unsafe { GetModuleHandleW(opengl_w.as_ptr()) };
    let gdi_mod = unsafe { GetModuleHandleW(gdi_w.as_ptr()) };
    if gl_mod.is_null() || gdi_mod.is_null() {
        return false;
    }

    let mut installed_any = false;
    unsafe {
        if let Some(addr) = GetProcAddress(gdi_mod, c"SwapBuffers".as_ptr().cast())
            && let Ok(orig) = MinHook::create_hook(addr as *mut c_void, detour_swap_buffers as *mut c_void)
        {
            let _ = ORIG_SWAP_BUFFERS.set(orig as usize);
            installed_any = true;
        }
        if let Some(addr) = GetProcAddress(gl_mod, c"wglSwapBuffers".as_ptr().cast())
            && let Ok(orig) = MinHook::create_hook(addr as *mut c_void, detour_wgl_swap_buffers as *mut c_void)
        {
            let _ = ORIG_WGL_SWAP_BUFFERS.set(orig as usize);
            installed_any = true;
        }
        if let Some(addr) = GetProcAddress(gl_mod, c"wglSwapLayerBuffers".as_ptr().cast())
            && let Ok(orig) = MinHook::create_hook(addr as *mut c_void, detour_wgl_swap_layer_buffers as *mut c_void)
        {
            let _ = ORIG_WGL_SWAP_LAYER_BUFFERS.set(orig as usize);
            installed_any = true;
        }
        if let Some(addr) = GetProcAddress(gl_mod, c"wglDeleteContext".as_ptr().cast())
            && let Ok(orig) = MinHook::create_hook(addr as *mut c_void, detour_wgl_delete_context as *mut c_void)
        {
            let _ = ORIG_WGL_DELETE_CONTEXT.set(orig as usize);
        }
        if installed_any {
            let _ = MinHook::enable_all_hooks();
            let _ = GL_HOOKED.set(());
        }
    }
    installed_any
}
