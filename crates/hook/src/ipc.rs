//! Shared memory boot/control session management inside the hooked target process.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use hook_ipc::{
    BOOT_MAGIC, FrameKind, GlBackend, HookApi, HookBootBlock, HookControlBlock, IPC_VERSION,
    RING_SLOTS, boot_name, ctrl_name, frame_event_name, shm_name, shm_total_bytes, to_wide_null,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};

struct Mapping {
    handle: HANDLE,
    view: NonNull<c_void>,
}

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn open(name: &str, size: usize, write: bool) -> Option<Self> {
        let w = to_wide_null(name);
        let access = if write { FILE_MAP_WRITE } else { FILE_MAP_READ };
        let handle = unsafe { OpenFileMappingW(access, 0, w.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        let view = unsafe { MapViewOfFile(handle, access, 0, 0, size) };
        let Some(ptr) = NonNull::new(view.Value) else {
            unsafe { CloseHandle(handle) };
            return None;
        };
        Some(Self { handle, view: ptr })
    }

    fn create_rw(name: &str, size: usize) -> Option<Self> {
        let w = to_wide_null(name);
        let hi = (size >> 32) as u32;
        let lo = size as u32;
        let handle = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, ptr::null(), PAGE_READWRITE, hi, lo, w.as_ptr())
        };
        if handle.is_null() {
            return None;
        }
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, size) };
        let Some(ptr) = NonNull::new(view.Value) else {
            unsafe { CloseHandle(handle) };
            return None;
        };
        Some(Self { handle, view: ptr })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.as_ptr() });
            let _ = CloseHandle(self.handle);
        }
    }
}

pub struct ShmRing {
    map: Mapping,
    slot_bytes: usize,
}

impl ShmRing {
    pub fn slot_slice_mut(&mut self, slot: usize) -> &mut [u8] {
        debug_assert!(slot < RING_SLOTS);
        let offset = slot * self.slot_bytes;
        unsafe { std::slice::from_raw_parts_mut(self.map.view.as_ptr().cast::<u8>().add(offset), self.slot_bytes) }
    }
}

pub struct ControlSession {
    pub pid: u32,
    pub nonce: u64,
    ctrl_map: Mapping,
    frame_event: HANDLE,
}

unsafe impl Send for ControlSession {}
unsafe impl Sync for ControlSession {}

impl ControlSession {
    pub fn open(pid: u32, nonce: u64) -> Option<Self> {
        let ctrl_map = Mapping::open(&ctrl_name(pid, nonce), size_of::<HookControlBlock>(), true)?;
        let ctrl = unsafe { &*ctrl_map.view.as_ptr().cast::<HookControlBlock>() };
        if !ctrl.is_valid() {
            return None;
        }
        let ev_w = to_wide_null(&frame_event_name(pid, nonce));
        let frame_event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, ev_w.as_ptr()) };
        if frame_event.is_null() {
            return None;
        }
        Some(Self { pid, nonce, ctrl_map, frame_event })
    }

    pub fn ctrl(&self) -> &HookControlBlock {
        unsafe { &*self.ctrl_map.view.as_ptr().cast::<HookControlBlock>() }
    }

    pub fn is_host_active(&self) -> bool {
        let c = self.ctrl();
        c.host_alive.load(Ordering::Acquire) != 0 && c.active.load(Ordering::Acquire) != 0
    }

    pub fn target_hwnd(&self) -> u64 {
        self.ctrl().target_hwnd.load(Ordering::Relaxed)
    }

    pub fn interval_ns(&self) -> u64 {
        self.ctrl().interval_ns.load(Ordering::Relaxed)
    }

    pub fn gl_backend(&self) -> GlBackend {
        GlBackend::from_u32(self.ctrl().gl_backend.load(Ordering::Relaxed))
    }

    pub fn create_shm_ring(&self, generation: u32, width: u32, height: u32) -> Option<ShmRing> {
        let total = shm_total_bytes(width, height)?;
        let slot_bytes = total / RING_SLOTS;
        let map = Mapping::create_rw(&shm_name(self.pid, self.nonce, generation), total)?;
        Some(ShmRing { map, slot_bytes })
    }

    pub fn next_generation(&self) -> u32 {
        self.ctrl().generation.load(Ordering::Acquire).saturating_add(1)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn publish_topology(
        &self,
        generation: u32,
        kind: FrameKind,
        api: HookApi,
        width: u32,
        height: u32,
        dxgi_format: u32,
        flip_y: bool,
        adapter_luid: (u32, i32),
        handles: &[u64; RING_SLOTS],
    ) -> u32 {
        let ctrl = self.ctrl();
        // Zero marks a transition. Release the new generation only once the
        // complete handle set and dimensions are visible to the host.
        ctrl.generation.store(0, Ordering::Release);
        ctrl.clear_slots();
        for (i, &h) in handles.iter().enumerate() {
            ctrl.slot_handles[i].store(h, Ordering::Relaxed);
        }
        ctrl.kind.store(kind as u32, Ordering::Relaxed);
        ctrl.api_used.store(api as u32, Ordering::Relaxed);
        ctrl.width.store(width, Ordering::Relaxed);
        ctrl.height.store(height, Ordering::Relaxed);
        ctrl.dxgi_format.store(dxgi_format, Ordering::Relaxed);
        ctrl.flip_y.store(u32::from(flip_y), Ordering::Relaxed);
        ctrl.adapter_luid_low.store(adapter_luid.0, Ordering::Relaxed);
        ctrl.adapter_luid_high.store(adapter_luid.1, Ordering::Relaxed);
        ctrl.generation.store(generation, Ordering::Release);
        generation
    }

    pub fn signal_frame(&self) {
        unsafe {
            let _ = SetEvent(self.frame_event);
        }
    }
}

impl Drop for ControlSession {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.frame_event);
        }
    }
}

pub struct BootReader {
    map: Mapping,
}

impl BootReader {
    pub fn open(pid: u32) -> Option<Self> {
        let map = Mapping::open(&boot_name(pid), size_of::<HookBootBlock>(), false)?;
        let b = unsafe { &*map.view.as_ptr().cast::<HookBootBlock>() };
        if b.magic != BOOT_MAGIC || b.version != IPC_VERSION {
            return None;
        }
        Some(Self { map })
    }

    pub fn snapshot(&self) -> (u64, u64, bool) {
        let b = unsafe { &*self.map.view.as_ptr().cast::<HookBootBlock>() };
        let seq = b.seq.load(Ordering::Acquire);
        let nonce = b.nonce.load(Ordering::Relaxed);
        let stop = b.stop.load(Ordering::Relaxed) != 0;
        (seq, nonce, stop)
    }
}

static SESSION: Mutex<Option<Arc<ControlSession>>> = Mutex::new(None);

pub fn set_session(session: Option<Arc<ControlSession>>) {
    *SESSION.lock().unwrap() = session;
}

pub fn current_session() -> Option<Arc<ControlSession>> {
    SESSION.lock().unwrap().clone()
}

pub fn qpc_now_ns() -> u64 {
    static FREQ: OnceLock<u64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1) as u64
    });
    let mut count = 0i64;
    unsafe { QueryPerformanceCounter(&mut count) };
    ((count.max(0) as u128 * 1_000_000_000) / freq as u128) as u64
}

pub struct FrameGate {
    next_due_ns: u64,
}

impl FrameGate {
    pub const fn new() -> Self {
        Self { next_due_ns: 0 }
    }

    pub fn should_wait_next(&self, now_ns: u64, interval_ns: u64) -> bool {
        interval_ns > 0 && self.next_due_ns > 0 && now_ns + (interval_ns / 4) < self.next_due_ns
    }

    pub fn mark_captured(&mut self, now_ns: u64, interval_ns: u64) {
        if interval_ns == 0 {
            return;
        }
        if self.next_due_ns == 0 || now_ns >= self.next_due_ns + interval_ns / 2 {
            self.next_due_ns = now_ns + interval_ns;
        } else {
            self.next_due_ns += interval_ns;
        }
    }
}

pub enum SizeAction {
    Ready,
    Skip,
    Rebuild(u32, u32),
}

pub struct ResizeDebouncer {
    active: (u32, u32),
    pending: Option<((u32, u32), u64)>,
}

impl ResizeDebouncer {
    pub const fn new() -> Self {
        Self { active: (0, 0), pending: None }
    }

    #[cfg(test)]
    pub fn active(&self) -> (u32, u32) {
        self.active
    }

    pub fn reset(&mut self) {
        self.active = (0, 0);
        self.pending = None;
    }

    pub fn check(&mut self, current: (u32, u32), now_ns: u64) -> SizeAction {
        if current.0 < 2 || current.1 < 2 {
            return SizeAction::Skip;
        }
        if self.active == (0, 0) {
            return SizeAction::Rebuild(current.0, current.1);
        }
        if current == self.active {
            self.pending = None;
            return SizeAction::Ready;
        }
        match self.pending {
            Some((sz, since)) if sz == current => {
                if now_ns.saturating_sub(since) >= 150_000_000 {
                    SizeAction::Rebuild(current.0, current.1)
                } else {
                    SizeAction::Skip
                }
            }
            _ => {
                self.pending = Some((current, now_ns));
                SizeAction::Skip
            }
        }
    }

    pub fn commit(&mut self, size: (u32, u32)) {
        self.active = size;
        self.pending = None;
    }
}
