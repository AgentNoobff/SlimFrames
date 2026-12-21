//! Only a local blit and fence submission run before SwapBuffers. Ownership
//! changes between GL and D3D are confined to a separate shared GL context.

use super::*;
use std::sync::{Arc, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;
use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
use windows_sys::Win32::Graphics::OpenGL::{
    DescribePixelFormat, GetPixelFormat, PIXELFORMATDESCRIPTOR, SetPixelFormat, glFinish, glFlush,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

const RENDERBUFFER: u32 = 0x8D41;
const BINDING: u32 = 0x8CA7;
const N: usize = 3;

struct Frame {
    slot: usize,
    fence: usize,
    pts: u64,
}

pub(super) struct Transfer {
    send: mpsc::SyncSender<Frame>,
    free: Arc<[AtomicBool; N]>,
    worker: JoinHandle<()>,
    buffers: [u32; N],
    fbos: [u32; N],
    source: (u32, u32),
    size: (u32, u32),
}

fn attach(gl: &GlProcs, fbo: u32, buffer: u32) -> bool {
    unsafe {
        (gl.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, fbo);
        (gl.attach_buffer)(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, RENDERBUFFER, buffer);
        (gl.gl_check_framebuffer_status)(GL_DRAW_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE
    }
}

// This context belongs to the worker. Never make Minecraft's own context
// current there or share its window DC between rendering threads.
struct WorkerContext(usize);

impl Drop for WorkerContext {
    fn drop(&mut self) {
        if let Some(orig) = ORIG_WGL_DELETE_CONTEXT.get() {
            let delete: FnWglDeleteContext = unsafe { std::mem::transmute(*orig) };
            unsafe { delete(self.0 as HGLRC) };
        }
    }
}

impl WorkerContext {
    fn run(self, format: i32, job: impl FnOnce()) {
        unsafe {
            let class = to_wide_null("STATIC");
            let hwnd = CreateWindowExW(0, class.as_ptr(), ptr::null(), WS_POPUP, 0, 0, 1, 1,
                ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null());
            if hwnd.is_null() { return; }
            let dc = GetDC(hwnd);
            if !dc.is_null() {
                let mut desc = PIXELFORMATDESCRIPTOR::default();
                if DescribePixelFormat(dc, format, size_of::<PIXELFORMATDESCRIPTOR>() as u32, &mut desc) != 0
                    && SetPixelFormat(dc, format, &desc) != 0
                    && wglMakeCurrent(dc, self.0 as HGLRC) != 0
                {
                    job();
                    wglMakeCurrent(ptr::null_mut(), ptr::null_mut());
                }
                ReleaseDC(hwnd, dc);
            }
            DestroyWindow(hwnd);
        }
    }
}

impl Transfer {
    pub(super) fn new(gl: &GlProcs, session: Arc<ControlSession>, source: (u32, u32)) -> Option<Self> {
        if !gl.has_interop() || ORIG_WGL_DELETE_CONTEXT.get().is_none() { return None; }
        let create: unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC = unsafe {
            let p = wglGetProcAddress(c"wglCreateContextAttribsARB".as_ptr().cast())?;
            if !valid_wgl_ptr(p as usize) { return None; }
            std::mem::transmute(p)
        };
        let dc = unsafe { wglGetCurrentDC() };
        let format = unsafe { GetPixelFormat(dc) };
        if format == 0 { return None; }
        let shared = unsafe { create(dc, wglGetCurrentContext(), ptr::null()) };
        if shared.is_null() { return None; }
        let context = WorkerContext(shared as usize);
        let _guard = unsafe { GlStateGuard::enter(gl, false) };
        let mut samples = 0;
        let mut old = 0;
        let mut buffers = [0; N];
        let mut fbos = [0; N];
        unsafe {
            (gl.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, 0);
            (gl.gl_get_integerv)(GL_SAMPLES, &mut samples);
            (gl.gl_get_integerv)(BINDING, &mut old);
            (gl.gen_buffers)(N as i32, buffers.as_mut_ptr());
            (gl.gl_gen_framebuffers)(N as i32, fbos.as_mut_ptr());
        }
        let size = transfer_size(&session, source, samples);
        let valid = (0..N).all(|i| {
            unsafe {
                (gl.bind_buffer)(RENDERBUFFER, buffers[i]);
                (gl.storage)(RENDERBUFFER, GL_RGBA8, size.0 as i32, size.1 as i32);
            }
            attach(gl, fbos[i], buffers[i])
        });
        unsafe { (gl.bind_buffer)(RENDERBUFFER, old as u32) };
        let cleanup = || unsafe {
            (gl.gl_delete_framebuffers)(N as i32, fbos.as_ptr());
            (gl.delete_buffers)(N as i32, buffers.as_ptr());
        };
        if !valid { cleanup(); return None; }
        unsafe { glFlush() };
        let (send, receive) = mpsc::sync_channel(N);
        let free = Arc::new(std::array::from_fn(|_| AtomicBool::new(true)));
        let slots = free.clone();
        let worker = std::thread::Builder::new().name("gl-transfer".into()).spawn(move || {
            context.run(format, || transfer_loop(session, size, buffers, slots, receive));
        });
        let Ok(worker) = worker else { cleanup(); return None; };
        Some(Self { send, free, worker, buffers, fbos, source, size })
    }

    pub(super) fn failed(&self) -> bool { self.worker.is_finished() }

    pub(super) fn capture(&self, gl: &GlProcs, read: u32, pts: u64) -> bool {
        let Some(slot) = self.free.iter().position(|f| f.load(Ordering::Acquire)) else { return false };
        let _guard = unsafe { GlStateGuard::enter(gl, false) };
        let fence = unsafe {
            (gl.gl_bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
            (gl.gl_read_buffer)(read);
            (gl.gl_bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.fbos[slot]);
            (gl.gl_draw_buffer)(GL_COLOR_ATTACHMENT0);
            (gl.gl_blit_framebuffer)(0, 0, self.source.0 as i32, self.source.1 as i32, 0, 0,
                self.size.0 as i32, self.size.1 as i32, GL_COLOR_BUFFER_BIT, GL_NEAREST);
            (gl.gl_fence_sync)(GL_SYNC_GPU_COMMANDS_COMPLETE, 0)
        };
        if fence.is_null() { return false; }
        self.free[slot].store(false, Ordering::Release);
        unsafe { glFlush() };
        if self.send.try_send(Frame { slot, fence: fence as usize, pts }).is_err() {
            unsafe { (gl.gl_delete_sync)(fence) };
            self.free[slot].store(true, Ordering::Release);
            return false;
        }
        true
    }

    pub(super) fn retire(self, gl: &GlProcs, current: bool) -> JoinHandle<()> {
        drop(self.send);
        // Attached renderbuffers live until both contexts release their FBOs.
        if current {
            unsafe {
                (gl.gl_delete_framebuffers)(N as i32, self.fbos.as_ptr());
                (gl.delete_buffers)(N as i32, self.buffers.as_ptr());
            }
        }
        self.worker
    }
}

fn transfer_loop(session: Arc<ControlSession>, size: (u32, u32), buffers: [u32; N],
                 free: Arc<[AtomicBool; N]>, receive: mpsc::Receiver<Frame>) {
    let Some(gl) = GlProcs::load() else { return };
    let mut fbos = [0; N];
    unsafe { (gl.gl_gen_framebuffers)(N as i32, fbos.as_mut_ptr()) };
    if !(0..N).all(|i| attach(&gl, fbos[i], buffers[i])) { return; }
    let Some(mut ring) = InteropRing::new(&gl, size.0, size.1) else { return };
    session.publish_topology(session.next_generation(), FrameKind::DxgiSharedHandle, HookApi::OpenGlInterop,
        size.0, size.1, ring.dxgi_format, false, ring.adapter_luid, &ring.handles);
    while session.ctrl().host_alive.load(Ordering::Acquire) != 0 {
        let mut frame = match receive.recv_timeout(Duration::from_millis(500)) {
            Ok(frame) => frame,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        // Discard superseded submissions. No other context reads those images.
        while let Ok(newer) = receive.try_recv() {
            unsafe { (gl.gl_delete_sync)(frame.fence as _) };
            free[frame.slot].store(true, Ordering::Release);
            frame = newer;
        }
        unsafe {
            (gl.wait_sync)(frame.fence as _, 0, u64::MAX);
            (gl.gl_delete_sync)(frame.fence as _);
        }
        if session.is_host_active() {
            ring.capture(&gl, &session, fbos[frame.slot], frame.pts);
        }
        // Only the worker waits for reads of the game's local texture to end.
        unsafe { glFinish() };
        free[frame.slot].store(true, Ordering::Release);
    }
    ring.destroy(&gl, true);
}
