//! In-process OpenGL and D3D10/11 capture hook DLL loaded via self-unhooking WH_GETMESSAGE.

mod com;
mod dxgi;
mod gl;
mod ipc;

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use hook_ipc::{
    WM_HOOK_UNHOOK, boot_name, guard_name, to_wide_null, wake_name,
};
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::{FILE_MAP_READ, OpenFileMappingW};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateThread, GetCurrentProcessId, INFINITE, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, MSG, UnhookWindowsHookEx,
};
use windows_sys::core::BOOL;

const DLL_PROCESS_ATTACH: u32 = 1;

fn boot_mapping_exists(pid: u32) -> bool {
    let name = to_wide_null(&boot_name(pid));
    let h = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()) };
    if h.is_null() {
        false
    } else {
        unsafe { CloseHandle(h) };
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        let pid = unsafe { GetCurrentProcessId() };
        if !boot_mapping_exists(pid) {
            return 1;
        }
        unsafe { DisableThreadLibraryCalls(hinst) };
        let mut pinned: HMODULE = ptr::null_mut();
        let _ = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                DllMain as *const u16,
                &mut pinned,
            )
        };
        let thread = unsafe { CreateThread(ptr::null(), 0, Some(init_thread), ptr::null(), 0, ptr::null_mut()) };
        if !thread.is_null() {
            unsafe { CloseHandle(thread) };
        }
    }
    1
}

/// Self-unhooking `WH_GETMESSAGE` callback posted by the host via `WM_HOOK_UNHOOK`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn get_msg_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let msg = unsafe { &*(lparam as *const MSG) };
        if msg.message == WM_HOOK_UNHOOK && msg.lParam != 0 {
            unsafe {
                let _ = UnhookWindowsHookEx(msg.lParam as HHOOK);
            }
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn init_thread(_param: *mut c_void) -> u32 {
    let pid = unsafe { GetCurrentProcessId() };
    let guard_w = to_wide_null(&guard_name(pid));
    let _guard_ev = unsafe { CreateEventW(ptr::null(), 1, 1, guard_w.as_ptr()) };
    let wake_w = to_wide_null(&wake_name(pid));
    let wake_ev = unsafe { CreateEventW(ptr::null(), 0, 0, wake_w.as_ptr()) };

    let mut boot = None;
    let mut last_seq = 0u64;

    loop {
        if boot.is_none() {
            boot = ipc::BootReader::open(pid);
        }
        if let Some(reader) = &boot {
            let (seq, nonce, stop) = reader.snapshot();
            let current_nonce = ipc::current_session().map(|s| s.nonce);
            if stop {
                ipc::set_session(None);
                dxgi::on_session_end();
                last_seq = seq;
            } else if nonce != 0 && (seq != last_seq || current_nonce != Some(nonce)) {
                if let Some(ctrl) = ipc::ControlSession::open(pid, nonce) {
                    last_seq = seq;
                    ipc::set_session(Some(Arc::new(ctrl)));
                }
            }
        }

        let gl_ready = gl::try_install_hooks();
        let dxgi_ready = dxgi::try_install_hooks();

        if let Some(sess) = ipc::current_session()
            && sess.ctrl().host_alive.load(Ordering::Acquire) == 0
        {
            ipc::set_session(None);
            dxgi::on_session_end();
        }

        if wake_ev.is_null() {
            std::thread::sleep(std::time::Duration::from_millis(250));
        } else {
            let timeout = match (gl_ready, dxgi_ready, dxgi::d3d12_hooked()) {
                (true, true, true) => INFINITE,
                (false, false, _) => 250,
                _ => 2_000,
            };
            let _ = unsafe { WaitForSingleObject(wake_ev, timeout) };
        }
    }

    #[allow(unreachable_code)]
    {
        if !wake_ev.is_null() {
            unsafe { CloseHandle(wake_ev) };
        }
        if !_guard_ev.is_null() {
            unsafe { CloseHandle(_guard_ev) };
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
        IID_ID3D12_RESOURCE, SLOT_SWAP_PRESENT, SLOT_SWAP_RESIZE_BUFFERS, SLOT_SWAP1_PRESENT1,
        SLOT_SWAP3_RESIZE_BUFFERS1, create_d3d11_device, create_d3d12_command_queue,
        create_d3d12_device, create_d3d12_swapchain, create_dummy_swapchain, d3d12_queue_desc,
        swapchain_backbuffer_at, swapchain3_current_backbuffer_index, test_d3d12, vtbl_addr,
        vtbl_fn,
    };
    use crate::ipc::{FrameGate, ResizeDebouncer, SizeAction};
    use hook_ipc::{FrameKind, GlBackend, HookApi, HookControlBlock, ctrl_name, frame_event_name};
    use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
    use windows_sys::Win32::Graphics::OpenGL::{
        ChoosePixelFormat, GL_COLOR_BUFFER_BIT, GL_SCISSOR_TEST, PFD_DOUBLEBUFFER,
        PFD_DRAW_TO_WINDOW, PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR,
        SetPixelFormat, SwapBuffers, glClear, glClearColor, glDisable, glEnable, glFinish,
        glScissor, wglCreateContext, wglDeleteContext, wglMakeCurrent,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
    };
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
    };
    use windows_sys::core::{HRESULT, PCWSTR};

    #[test]
    fn dll_main_without_boot_mapping_is_a_safe_noop() {
        // Loading outside an injected target without `boot-{pid}` must return TRUE cleanly.
        assert_eq!(boot_mapping_exists(unsafe { GetCurrentProcessId() }), false);
        let ok = unsafe { DllMain(ptr::null_mut(), DLL_PROCESS_ATTACH, ptr::null_mut()) };
        assert_eq!(ok, 1);
    }

    #[test]
    fn resize_debouncer_waits_150ms_and_commits_new_size() {
        let mut d = ResizeDebouncer::new();
        assert!(matches!(d.check((0, 0), 0), SizeAction::Skip));
        assert!(matches!(d.check((1280, 720), 10_000_000), SizeAction::Rebuild(1280, 720)));
        d.commit((1280, 720));
        assert!(matches!(d.check((1280, 720), 20_000_000), SizeAction::Ready));

        assert!(matches!(d.check((900, 600), 30_000_000), SizeAction::Skip));
        assert!(matches!(d.check((900, 600), 100_000_000), SizeAction::Skip));
        assert!(matches!(d.check((920, 610), 120_000_000), SizeAction::Skip));
        assert!(matches!(d.check((920, 610), 260_000_000), SizeAction::Skip));
        assert!(matches!(d.check((920, 610), 280_000_000), SizeAction::Rebuild(920, 610)));
        d.commit((920, 610));
        assert_eq!(d.active(), (920, 610));
    }

    #[test]
    fn frame_gate_accepts_jittery_60hz_and_caps_high_fps() {
        let interval = hook_ipc::frame_interval_ns(60);
        let mut gate = FrameGate::new();
        let mut accepted = 0;
        for i in 0..240u64 {
            let now = i * 4_166_666;
            if !gate.should_wait_next(now, interval) {
                accepted += 1;
                gate.mark_captured(now, interval);
            }
        }
        assert!((58..=61).contains(&accepted), "got {accepted}");
    }

    static TEST_GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn dummy_dxgi_and_opengl_vtable_and_hooks_work_on_hardware() {
        let _test_guard = TEST_GPU_LOCK.lock().unwrap();
        unsafe {
            if create_d3d11_device().is_none() {
                return eprintln!("skipped, no D3D11 hardware");
            }
            let class = to_wide_null("STATIC");
            let title = to_wide_null("sf_hook_test");
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr() as PCWSTR,
                title.as_ptr() as PCWSTR,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                128,
                128,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if hwnd.is_null() {
                return eprintln!("skipped, no window");
            }
            let Some((swap, _dev)) = create_dummy_swapchain(hwnd) else {
                DestroyWindow(hwnd);
                return eprintln!("skipped, no swapchain");
            };
            drop(swap);

            // Exercise OpenGL context creation and hook installation cleanly.
            let hdc = GetDC(hwnd);
            let mut pfd: PIXELFORMATDESCRIPTOR = std::mem::zeroed();
            pfd.nSize = size_of::<PIXELFORMATDESCRIPTOR>() as u16;
            pfd.nVersion = 1;
            pfd.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER;
            pfd.iPixelType = PFD_TYPE_RGBA;
            pfd.cColorBits = 32;
            let pf = ChoosePixelFormat(hdc, &pfd);
            if pf != 0 && SetPixelFormat(hdc, pf, &pfd) != 0 {
                let glrc = wglCreateContext(hdc);
                if !glrc.is_null() {
                    let _ = wglMakeCurrent(hdc, glrc);
                    assert!(gl::try_install_hooks());
                    assert!(dxgi::try_install_hooks());
                    let _ = SwapBuffers(hdc);
                    let _ = wglMakeCurrent(ptr::null_mut(), ptr::null_mut());
                    let _ = wglDeleteContext(glrc);
                }
            }
            let _ = ReleaseDC(hwnd, hdc);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn opengl_interop_pbo_and_dxgi_present_capture_real_frames() {
        let _test_guard = TEST_GPU_LOCK.lock().unwrap();
        unsafe {
            if create_d3d11_device().is_none() {
                return eprintln!("skipped, no D3D11 hardware");
            }
            let class = to_wide_null("STATIC");
            let title = to_wide_null("sf_hook_capture_test");
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr() as PCWSTR,
                title.as_ptr() as PCWSTR,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                160,
                120,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if hwnd.is_null() {
                return eprintln!("skipped, no window");
            }

            let pid = GetCurrentProcessId();
            let nonce = 0xCAFE_BABEu64;
            let ctrl_w = to_wide_null(&ctrl_name(pid, nonce));
            let ctrl_map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                size_of::<HookControlBlock>() as u32,
                ctrl_w.as_ptr(),
            );
            assert!(!ctrl_map.is_null());
            let view = MapViewOfFile(ctrl_map, FILE_MAP_WRITE, 0, 0, size_of::<HookControlBlock>());
            assert!(!view.Value.is_null());
            let ctrl = &mut *view.Value.cast::<HookControlBlock>();
            ctrl.init(hwnd as usize as u64, 240, GlBackend::Interop, true);

            let ev_w = to_wide_null(&frame_event_name(pid, nonce));
            let frame_ev = CreateEventW(ptr::null(), 0, 0, ev_w.as_ptr());
            assert!(!frame_ev.is_null());

            let session = Arc::new(ipc::ControlSession::open(pid, nonce).unwrap());
            ipc::set_session(Some(session));

            // 1. D3D11 DXGI SwapChain Present capture check.
            if let Some((swap, _dev)) = create_dummy_swapchain(hwnd) {
                assert!(dxgi::try_install_hooks());
                let present: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT =
                    vtbl_fn(swap.as_ptr(), SLOT_SWAP_PRESENT);
                let _ = present(swap.as_ptr(), 0, 0);
                assert_eq!(ctrl.kind.load(Ordering::Acquire), FrameKind::DxgiSharedHandle as u32);
                assert_eq!(ctrl.api_used.load(Ordering::Acquire), HookApi::D3d1011 as u32);
                assert_eq!(ctrl.flip_y.load(Ordering::Acquire), 0);
                let (slot, _) = ctrl.try_acquire_latest_ready().expect("dxgi frame published");
                assert_ne!(ctrl.slot_handles[slot].load(Ordering::Acquire), 0);
                ctrl.mark_free(slot);
                drop(swap);
            }

            // 2. OpenGL Interop & PBO capture checks.
            let hdc = GetDC(hwnd);
            let mut pfd: PIXELFORMATDESCRIPTOR = std::mem::zeroed();
            pfd.nSize = size_of::<PIXELFORMATDESCRIPTOR>() as u16;
            pfd.nVersion = 1;
            pfd.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER;
            pfd.iPixelType = PFD_TYPE_RGBA;
            pfd.cColorBits = 32;
            let pf = ChoosePixelFormat(hdc, &pfd);
            if pf != 0 && SetPixelFormat(hdc, pf, &pfd) != 0 {
                let glrc = wglCreateContext(hdc);
                if !glrc.is_null() {
                    assert!(gl::try_install_hooks());
                    let _ = wglMakeCurrent(hdc, glrc);

                    // 2a. WGL_NV_DX_interop2 mode.
                    let nonce_gl1 = nonce + 1;
                    let c1_w = to_wide_null(&ctrl_name(pid, nonce_gl1));
                    let c1_map = CreateFileMappingW(INVALID_HANDLE_VALUE, ptr::null(), PAGE_READWRITE, 0, size_of::<HookControlBlock>() as u32, c1_w.as_ptr());
                    let c1_view = MapViewOfFile(c1_map, FILE_MAP_WRITE, 0, 0, size_of::<HookControlBlock>());
                    let c1 = &mut *c1_view.Value.cast::<HookControlBlock>();
                    c1.init(hwnd as usize as u64, 240, GlBackend::Interop, true);
                    let e1_w = to_wide_null(&frame_event_name(pid, nonce_gl1));
                    let e1 = CreateEventW(ptr::null(), 0, 0, e1_w.as_ptr());
                    ipc::set_session(Some(Arc::new(ipc::ControlSession::open(pid, nonce_gl1).unwrap())));

                    let mut got_interop = None;
                    // Driver context creation is asynchronous and may be cold on CI.
                    for _ in 0..80 {
                        glClearColor(0.0, 1.0, 0.0, 1.0);
                        glClear(GL_COLOR_BUFFER_BIT);
                        glFinish();
                        let _ = SwapBuffers(hdc);
                        std::thread::sleep(std::time::Duration::from_millis(4));
                        if let Some((s, _)) = c1.try_acquire_latest_ready() {
                            got_interop = Some(s);
                            break;
                        }
                    }
                    eprintln!("GL transfer API {} (1 = shared GPU, 2 = buffered)", c1.api_used.load(Ordering::Acquire));
                    if c1.api_used.load(Ordering::Acquire) == HookApi::OpenGlInterop as u32 {
                        assert_eq!(c1.kind.load(Ordering::Acquire), FrameKind::DxgiSharedHandle as u32);
                        assert_eq!(c1.flip_y.load(Ordering::Acquire), 0);
                        let s = got_interop.expect("interop frame published");
                        assert_ne!(c1.slot_handles[s].load(Ordering::Acquire), 0);
                        c1.mark_free(s);
                    }

                    // 2b. Triple-PBO mode with reconnect in the same GL context and upright BGRA verify.
                    let nonce_gl2 = nonce + 2;
                    let c2_w = to_wide_null(&ctrl_name(pid, nonce_gl2));
                    let c2_map = CreateFileMappingW(INVALID_HANDLE_VALUE, ptr::null(), PAGE_READWRITE, 0, size_of::<HookControlBlock>() as u32, c2_w.as_ptr());
                    let c2_view = MapViewOfFile(c2_map, FILE_MAP_WRITE, 0, 0, size_of::<HookControlBlock>());
                    let c2 = &mut *c2_view.Value.cast::<HookControlBlock>();
                    c2.init(hwnd as usize as u64, 240, GlBackend::Pbo, true);
                    let e2_w = to_wide_null(&frame_event_name(pid, nonce_gl2));
                    let e2 = CreateEventW(ptr::null(), 0, 0, e2_w.as_ptr());
                    ipc::set_session(Some(Arc::new(ipc::ControlSession::open(pid, nonce_gl2).unwrap())));

                    let mut got_pbo = None;
                    for _ in 0..40 {
                        // Draw blue on bottom half (y < h/2) and red on top half (y >= h/2) with scissor active.
                        glDisable(GL_SCISSOR_TEST);
                        glClearColor(0.0, 0.0, 1.0, 1.0);
                        glClear(GL_COLOR_BUFFER_BIT);
                        glEnable(GL_SCISSOR_TEST);
                        glScissor(0, 40, 160, 120);
                        glClearColor(1.0, 0.0, 0.0, 1.0);
                        glClear(GL_COLOR_BUFFER_BIT);
                        glFinish();
                        let _ = SwapBuffers(hdc);
                        glDisable(GL_SCISSOR_TEST);
                        std::thread::sleep(std::time::Duration::from_millis(8));
                        if let Some((slot, _)) = c2.try_acquire_latest_ready() {
                            got_pbo = Some(slot);
                            break;
                        }
                    }
                    let slot = got_pbo.expect("Triple-PBO must publish ready frame");
                    assert_eq!(c2.api_used.load(Ordering::Acquire), HookApi::OpenGlPbo as u32);
                    assert_eq!(c2.kind.load(Ordering::Acquire), FrameKind::ShmemBgra as u32);
                    assert_eq!(c2.flip_y.load(Ordering::Acquire), 1);
                    let w = c2.width.load(Ordering::Acquire) as usize;
                    let h = c2.height.load(Ordering::Acquire) as usize;
                    let shm_w = to_wide_null(&hook_ipc::shm_name(pid, nonce_gl2, c2.generation.load(Ordering::Acquire)));
                    let shm_h = OpenFileMappingW(FILE_MAP_WRITE, 0, shm_w.as_ptr());
                    assert!(!shm_h.is_null());
                    let bytes = hook_ipc::shm_total_bytes(w as u32, h as u32).unwrap();
                    let shm_v = MapViewOfFile(shm_h, FILE_MAP_WRITE, 0, 0, bytes);
                    let slot_bytes = bytes / hook_ipc::RING_SLOTS;
                    let frame = std::slice::from_raw_parts(shm_v.Value.cast::<u8>().add(slot * slot_bytes), slot_bytes);
                    // Raw GL PBO row 0 is bottom blue [255, 0, 0], top row (h-1) is red [0, 0, 255].
                    assert_eq!((frame[0], frame[1], frame[2]), (255, 0, 0), "GL bottom row must be blue");
                    let top = (h - 1) * w * 4;
                    assert_eq!((frame[top], frame[top + 1], frame[top + 2]), (0, 0, 255), "GL top row must be red");
                    c2.mark_free(slot);
                    let _ = UnmapViewOfFile(shm_v);
                    let _ = CloseHandle(shm_h);

                    let _ = CloseHandle(e2);
                    let _ = UnmapViewOfFile(c2_view);
                    let _ = CloseHandle(c2_map);
                    let _ = CloseHandle(e1);
                    let _ = UnmapViewOfFile(c1_view);
                    let _ = CloseHandle(c1_map);

                    let _ = wglMakeCurrent(ptr::null_mut(), ptr::null_mut());
                    let _ = wglDeleteContext(glrc);
                }
            }
            ipc::set_session(None);
            dxgi::on_session_end();
            let _ = ReleaseDC(hwnd, hdc);
            let _ = CloseHandle(frame_ev);
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
            let _ = CloseHandle(ctrl_map);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn d3d12_queue_hook_captures_frames_cross_device_and_survives_resize_buffers() {
        let _test_guard = TEST_GPU_LOCK.lock().unwrap();
        unsafe {
            let Some(d3d12_dev) = create_d3d12_device() else {
                return eprintln!("skipped, no D3D12 hardware");
            };
            let Some((dev11, ctx11)) = create_d3d11_device() else {
                return eprintln!("skipped, no D3D11 hardware");
            };
            let direct_queue = create_d3d12_command_queue(&d3d12_dev, D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let copy_queue = create_d3d12_command_queue(&d3d12_dev, test_d3d12::D3D12_COMMAND_LIST_TYPE_COPY).unwrap();
            assert_eq!(d3d12_queue_desc(direct_queue.as_ptr()).r#type, D3D12_COMMAND_LIST_TYPE_DIRECT);
            assert_eq!(d3d12_queue_desc(copy_queue.as_ptr()).r#type, test_d3d12::D3D12_COMMAND_LIST_TYPE_COPY);

            assert!(dxgi::try_install_hooks());
            assert!(dxgi::d3d12_hooked());

            let class = to_wide_null("STATIC");
            let title = to_wide_null("sf_d3d12_hook_test");
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr() as PCWSTR,
                title.as_ptr() as PCWSTR,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                160,
                120,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if hwnd.is_null() {
                return eprintln!("skipped, no window");
            }

            let Some(swap) = create_d3d12_swapchain(&direct_queue, hwnd, 160, 120, DXGI_FORMAT_R8G8B8A8_UNORM, 2) else {
                let _ = DestroyWindow(hwnd);
                return eprintln!("skipped, no D3D12 swapchain");
            };
            let rtv_heap = test_d3d12::create_rtv_heap(&d3d12_dev, 2).unwrap();
            let rtv_inc = test_d3d12::rtv_increment(&d3d12_dev);
            let rtv_base = test_d3d12::heap_cpu_start(&rtv_heap);
            let alloc = test_d3d12::create_command_allocator(&d3d12_dev).unwrap();
            let cmd = test_d3d12::create_command_list(&d3d12_dev, &alloc).unwrap();
            let _ = test_d3d12::close_cmd_list(&cmd);
            let fence = test_d3d12::create_fence(&d3d12_dev).unwrap();
            let fence_ev = CreateEventW(ptr::null(), 0, 0, ptr::null());
            assert!(!fence_ev.is_null());

            let pid = GetCurrentProcessId();
            let nonce = 0xD3D1_2000u64;
            let ctrl_w = to_wide_null(&ctrl_name(pid, nonce));
            let ctrl_map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                size_of::<HookControlBlock>() as u32,
                ctrl_w.as_ptr(),
            );
            assert!(!ctrl_map.is_null());
            let view = MapViewOfFile(ctrl_map, FILE_MAP_WRITE, 0, 0, size_of::<HookControlBlock>());
            assert!(!view.Value.is_null());
            let ctrl = &mut *view.Value.cast::<HookControlBlock>();
            ctrl.init(hwnd as usize as u64, 240, GlBackend::Auto, true);
            let ev_w = to_wide_null(&frame_event_name(pid, nonce));
            let frame_ev = CreateEventW(ptr::null(), 0, 0, ev_w.as_ptr());
            assert!(!frame_ev.is_null());
            ipc::set_session(Some(Arc::new(ipc::ControlSession::open(pid, nonce).unwrap())));

            let mut fence_val = 1u64;
            let render_and_present = |w: i32, h: i32, top_rgba: [f32; 4], bottom_rgba: [f32; 4], fence_val: &mut u64| {
                let idx = swapchain3_current_backbuffer_index(swap.as_ptr()).unwrap();
                let bb = swapchain_backbuffer_at(swap.as_ptr(), idx, &IID_ID3D12_RESOURCE).unwrap();
                let rtv = test_d3d12::CpuDescriptorHandle { ptr: rtv_base.ptr + (idx as usize) * rtv_inc };
                test_d3d12::create_rtv(&d3d12_dev, &bb, rtv);
                assert!(test_d3d12::reset_alloc(&alloc) >= 0);
                assert!(test_d3d12::reset_cmd_list(&cmd, &alloc) >= 0);
                test_d3d12::transition(&cmd, &bb, 0, test_d3d12::D3D12_RESOURCE_STATE_RENDER_TARGET);
                let top_rect = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: w, bottom: h / 2 };
                let bot_rect = windows_sys::Win32::Foundation::RECT { left: 0, top: h / 2, right: w, bottom: h };
                test_d3d12::clear_rtv(&cmd, rtv, top_rgba, Some(&top_rect));
                test_d3d12::clear_rtv(&cmd, rtv, bottom_rgba, Some(&bot_rect));
                test_d3d12::transition(&cmd, &bb, test_d3d12::D3D12_RESOURCE_STATE_RENDER_TARGET, 0);
                assert!(test_d3d12::close_cmd_list(&cmd) >= 0);
                drop(bb);

                test_d3d12::queue_execute(&direct_queue, &[cmd.as_ptr()]);
                // Ensure non-DIRECT queue execution does not replace the tracked DIRECT queue.
                test_d3d12::queue_execute(&copy_queue, &[]);

                let present: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT =
                    vtbl_fn(swap.as_ptr(), SLOT_SWAP_PRESENT);
                assert!(present(swap.as_ptr(), 0, 0) >= 0);

                assert!(test_d3d12::queue_signal(&direct_queue, &fence, *fence_val) >= 0);
                test_d3d12::fence_wait(&fence, *fence_val, fence_ev);
                *fence_val += 1;
            };

            // 1. Capture RGBA8 frame (top red, bottom blue) and verify cross-device D3D11 readback.
            render_and_present(160, 120, [1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], &mut fence_val);
            assert_eq!(ctrl.api_used.load(Ordering::Acquire), HookApi::D3d12 as u32);
            assert_eq!(ctrl.kind.load(Ordering::Acquire), FrameKind::DxgiSharedHandle as u32);
            assert_eq!(ctrl.width.load(Ordering::Acquire), 160);
            assert_eq!(ctrl.height.load(Ordering::Acquire), 120);
            assert_eq!(ctrl.dxgi_format.load(Ordering::Acquire), DXGI_FORMAT_R8G8B8A8_UNORM);
            assert_eq!(ctrl.flip_y.load(Ordering::Acquire), 0);

            let (slot, _) = ctrl.try_acquire_latest_ready().expect("d3d12 frame published");
            let raw_handle = ctrl.slot_handles[slot].load(Ordering::Acquire);
            assert_ne!(raw_handle, 0);
            let px = test_d3d12::d3d11_read_shared_pixels(
                &dev11,
                &ctx11,
                raw_handle as usize as *mut c_void,
                160,
                120,
                DXGI_FORMAT_R8G8B8A8_UNORM,
            )
            .expect("native D3D11 device opened D3D11On12 shared texture");
            assert_eq!((px[0], px[1], px[2], px[3]), (255, 0, 0, 255));
            let bot = 119 * 160 * 4;
            assert_eq!((px[bot], px[bot + 1], px[bot + 2], px[bot + 3]), (0, 0, 255, 255));
            ctrl.mark_free(slot);

            // 2. ResizeBuffers while D3d12Ring is active must cleanly release wrapped buffers first.
            let resize: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> HRESULT =
                vtbl_fn(swap.as_ptr(), SLOT_SWAP_RESIZE_BUFFERS);
            let hr = resize(swap.as_ptr(), 2, 240, 180, DXGI_FORMAT_B8G8R8A8_UNORM, 0);
            assert!(hr >= 0, "ResizeBuffers failed with {hr:#x}");

            // First frame at the new size starts the 150ms resize debounce window.
            render_and_present(240, 180, [0.0, 1.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], &mut fence_val);
            std::thread::sleep(std::time::Duration::from_millis(165));
            render_and_present(240, 180, [0.0, 1.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], &mut fence_val);
            assert_eq!(ctrl.width.load(Ordering::Acquire), 240);
            assert_eq!(ctrl.height.load(Ordering::Acquire), 180);
            assert_eq!(ctrl.dxgi_format.load(Ordering::Acquire), DXGI_FORMAT_B8G8R8A8_UNORM);
            let (slot2, _) = ctrl.try_acquire_latest_ready().expect("d3d12 resized frame published");
            let raw_handle2 = ctrl.slot_handles[slot2].load(Ordering::Acquire);
            let px2 = test_d3d12::d3d11_read_shared_pixels(
                &dev11,
                &ctx11,
                raw_handle2 as usize as *mut c_void,
                240,
                180,
                DXGI_FORMAT_B8G8R8A8_UNORM,
            )
            .expect("native D3D11 device opened resized D3D11On12 shared texture");
            assert_eq!((px2[0], px2[1], px2[2], px2[3]), (0, 255, 0, 255));
            ctrl.mark_free(slot2);

            // Verify D3D11 and D3D12 swapchains resolve to the same hooked DXGI vtable slots.
            let probe_hwnd = CreateWindowExW(
                0,
                class.as_ptr() as PCWSTR,
                title.as_ptr() as PCWSTR,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                64,
                64,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if !probe_hwnd.is_null() {
                if let Some((swap11, _dev11)) = create_dummy_swapchain(probe_hwnd) {
                    assert_eq!(
                        vtbl_addr(swap11.as_ptr(), SLOT_SWAP_PRESENT),
                        vtbl_addr(swap.as_ptr(), SLOT_SWAP_PRESENT)
                    );
                    assert_eq!(
                        vtbl_addr(swap11.as_ptr(), SLOT_SWAP_RESIZE_BUFFERS),
                        vtbl_addr(swap.as_ptr(), SLOT_SWAP_RESIZE_BUFFERS)
                    );
                }
                let _ = DestroyWindow(probe_hwnd);
            }

            // 3. ResizeBuffers1 to 3 backbuffers must tear down wrapped buffers cleanly and capture via Present1.
            let sc3 = swap.query_interface(&crate::com::IID_IDXGI_SWAP_CHAIN3).unwrap();
            let resize1: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32, *const u32, *const *mut c_void) -> HRESULT =
                vtbl_fn(sc3.as_ptr(), SLOT_SWAP3_RESIZE_BUFFERS1);
            let masks = [1u32, 1u32, 1u32];
            let queues = [direct_queue.as_ptr(), direct_queue.as_ptr(), direct_queue.as_ptr()];
            let hr1 = resize1(sc3.as_ptr(), 3, 240, 180, DXGI_FORMAT_B8G8R8A8_UNORM, 0, masks.as_ptr(), queues.as_ptr());
            assert!(hr1 >= 0, "ResizeBuffers1 failed with {hr1:#x}");
            drop(sc3);

            // Same-size ResizeBuffers1 keeps debouncer active size and rebuilds immediately on Present1.
            let rtv_heap3 = test_d3d12::create_rtv_heap(&d3d12_dev, 3).unwrap();
            let rtv_base3 = test_d3d12::heap_cpu_start(&rtv_heap3);
            #[repr(C)]
            struct PresentParams {
                dirty_count: u32,
                dirty_rects: *const c_void,
                scroll_rect: *const c_void,
                scroll_offset: *const c_void,
            }
            let params = PresentParams {
                dirty_count: 0,
                dirty_rects: ptr::null(),
                scroll_rect: ptr::null(),
                scroll_offset: ptr::null(),
            };
            let present1: unsafe extern "system" fn(*mut c_void, u32, u32, *const PresentParams) -> HRESULT =
                vtbl_fn(swap.as_ptr(), SLOT_SWAP1_PRESENT1);
            for frame_idx in 0..3u32 {
                let idx = swapchain3_current_backbuffer_index(swap.as_ptr()).unwrap();
                let bb = swapchain_backbuffer_at(swap.as_ptr(), idx, &IID_ID3D12_RESOURCE).unwrap();
                let rtv = test_d3d12::CpuDescriptorHandle { ptr: rtv_base3.ptr + (idx as usize) * rtv_inc };
                test_d3d12::create_rtv(&d3d12_dev, &bb, rtv);
                assert!(test_d3d12::reset_alloc(&alloc) >= 0);
                assert!(test_d3d12::reset_cmd_list(&cmd, &alloc) >= 0);
                test_d3d12::transition(&cmd, &bb, 0, test_d3d12::D3D12_RESOURCE_STATE_RENDER_TARGET);
                test_d3d12::clear_rtv(&cmd, rtv, [0.0, 0.0, 1.0, 1.0], None);
                test_d3d12::transition(&cmd, &bb, test_d3d12::D3D12_RESOURCE_STATE_RENDER_TARGET, 0);
                assert!(test_d3d12::close_cmd_list(&cmd) >= 0);
                drop(bb);
                test_d3d12::queue_execute(&direct_queue, &[cmd.as_ptr()]);
                assert!(present1(swap.as_ptr(), 0, 0, &params) >= 0);
                assert!(test_d3d12::queue_signal(&direct_queue, &fence, fence_val) >= 0);
                test_d3d12::fence_wait(&fence, fence_val, fence_ev);
                fence_val += 1;
                if frame_idx == 2 {
                    let (s3, _) = ctrl.try_acquire_latest_ready().expect("triple-buffered Present1 frame published");
                    ctrl.mark_free(s3);
                }
            }

            ipc::set_session(None);
            dxgi::on_session_end();
            drop(swap);
            let _ = CloseHandle(fence_ev);
            let _ = CloseHandle(frame_ev);
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
            let _ = CloseHandle(ctrl_map);
            let _ = DestroyWindow(hwnd);
        }
    }
}
