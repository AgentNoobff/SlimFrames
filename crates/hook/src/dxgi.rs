//! Direct3D 10/11 and Direct3D 12 DXGI swapchain and command queue hooks.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use hook_ipc::{FrameKind, HookApi, RING_SLOTS, to_wide_null};
use minhook::MinHook;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GA_ROOT, GetAncestor, GetClientRect, WS_POPUP,
};
use windows_sys::core::{HRESULT, PCWSTR};

use crate::com::{
    ComPtr, D3D12_COMMAND_LIST_TYPE_DIRECT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM, DxgiFormat,
    IID_ID3D11_DEVICE, IID_ID3D12_DEVICE, IID_ID3D12_RESOURCE, IID_IDXGI_SWAP_CHAIN1,
    IID_IDXGI_SWAP_CHAIN3, SLOT_D3D12_QUEUE_EXECUTE_COMMAND_LISTS, SLOT_SWAP_PRESENT,
    SLOT_SWAP_RESIZE_BUFFERS, SLOT_SWAP1_PRESENT1, SLOT_SWAP3_RESIZE_BUFFERS1,
    create_d3d12_command_queue, create_d3d12_device, create_dummy_d3d12_swapchain,
    create_dummy_swapchain, create_shared_texture, ctx_copy_resource, ctx_flush,
    ctx_resolve_subresource, d3d11on12_acquire, d3d11on12_create_device, d3d11on12_release,
    d3d11on12_wrap_backbuffer, d3d12_device_removed_reason, d3d12_queue_desc, d3d12_queue_device,
    device_immediate_context, module_loaded, swapchain_backbuffer, swapchain_backbuffer_at,
    swapchain_desc1, swapchain_device_iid, swapchain_hwnd_info,
    swapchain3_current_backbuffer_index, tex_desc, vtbl_addr,
};
use crate::ipc::{
    ControlSession, FrameGate, ResizeDebouncer, SizeAction, current_session, qpc_now_ns,
};

const DXGI_PRESENT_TEST: u32 = 0x0000_0001;
const MAX_TRACKED_QUEUES: usize = 8;

type FnPresent = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type FnPresent1 = unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void) -> HRESULT;
type FnResizeBuffers =
    unsafe extern "system" fn(*mut c_void, u32, u32, u32, DxgiFormat, u32) -> HRESULT;
type FnResizeBuffers1 = unsafe extern "system" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    DxgiFormat,
    u32,
    *const u32,
    *const *mut c_void,
) -> HRESULT;
type FnExecuteCommandLists =
    unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

static ORIG_PRESENT: OnceLock<usize> = OnceLock::new();
static ORIG_PRESENT1: OnceLock<usize> = OnceLock::new();
static ORIG_RESIZE_BUFFERS: OnceLock<usize> = OnceLock::new();
static ORIG_RESIZE_BUFFERS1: OnceLock<usize> = OnceLock::new();
static ORIG_EXECUTE_COMMAND_LISTS: OnceLock<usize> = OnceLock::new();
static DXGI_HOOKED: OnceLock<()> = OnceLock::new();
static D3D12_HOOKED: OnceLock<()> = OnceLock::new();
static DXGI_INSTALL_LOCK: Mutex<()> = Mutex::new(());
static HAS_ACTIVE_RING: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<DxgiHookState>> = Mutex::new(None);
static QUEUE_STATE: Mutex<QueueTracker> = Mutex::new(QueueTracker::new());

thread_local! {
    static DXGI_DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn supported_format(fmt: DxgiFormat) -> bool {
    matches!(
        fmt,
        DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | 88
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
    )
}

fn strip_srgb(fmt: DxgiFormat) -> DxgiFormat {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

struct QueueEntry {
    device: usize,
    queue: ComPtr,
}

struct QueueTracker {
    entries: [Option<QueueEntry>; MAX_TRACKED_QUEUES],
    len: usize,
}

impl QueueTracker {
    const fn new() -> Self {
        Self { entries: [const { None }; MAX_TRACKED_QUEUES], len: 0 }
    }

    fn contains_and_touch(&mut self, queue_ptr: usize) -> bool {
        for i in 0..self.len {
            if self.entries[i].as_ref().is_some_and(|e| e.queue.as_ptr() as usize == queue_ptr) {
                if i > 0 {
                    self.entries[0..=i].rotate_right(1);
                }
                return true;
            }
        }
        false
    }

    fn insert_mru(&mut self, device: usize, queue: ComPtr) {
        if self.contains_and_touch(queue.as_ptr() as usize) {
            return;
        }
        let entry = QueueEntry { device, queue };
        if self.len < MAX_TRACKED_QUEUES {
            self.entries[self.len] = Some(entry);
            self.len += 1;
            self.entries[0..self.len].rotate_right(1);
        } else {
            self.entries[MAX_TRACKED_QUEUES - 1] = Some(entry);
            self.entries[..MAX_TRACKED_QUEUES].rotate_right(1);
        }
    }

    fn lookup_device(&self, device: usize) -> Option<ComPtr> {
        for i in 0..self.len {
            if let Some(e) = &self.entries[i]
                && e.device == device
            {
                return Some(e.queue.clone());
            }
        }
        None
    }

    fn evict_device(&mut self, device: usize) {
        let mut write = 0;
        for read in 0..self.len {
            let keep = self.entries[read].as_ref().is_some_and(|e| e.device != device);
            if keep {
                if write != read {
                    self.entries[write] = self.entries[read].take();
                }
                write += 1;
            } else {
                self.entries[read] = None;
            }
        }
        self.len = write;
    }

    fn clear(&mut self) {
        for slot in &mut self.entries[..self.len] {
            *slot = None;
        }
        self.len = 0;
    }
}

struct DxgiRing {
    swapchain: usize,
    context: ComPtr,
    slots: Vec<ComPtr>,
    handles: [u64; RING_SLOTS],
    adapter_luid: (u32, i32),
    format: DxgiFormat,
    shared_format: DxgiFormat,
    cursor: usize,
}

unsafe impl Send for DxgiRing {}

impl DxgiRing {
    fn new(swapchain: usize, device: &ComPtr, width: u32, height: u32, format: DxgiFormat, msaa: bool) -> Option<Self> {
        let context = device_immediate_context(device)?;
        let adapter_luid = crate::com::d3d11_device_adapter_luid(device);
        let shared_format = if msaa { format } else { strip_srgb(format) };
        let mut slots = Vec::with_capacity(RING_SLOTS);
        let mut handles = [0u64; RING_SLOTS];
        for h in &mut handles {
            let (tex, raw_handle) = create_shared_texture(device, width, height, shared_format)?;
            *h = raw_handle as usize as u64;
            slots.push(tex);
        }
        Some(Self { swapchain, context, slots, handles, adapter_luid, format, shared_format, cursor: 0 })
    }

    fn capture(&mut self, session: &ControlSession, backbuffer: &ComPtr, msaa: bool, now_ns: u64) -> bool {
        let Some(slot_idx) = session.ctrl().try_acquire_write(self.cursor) else {
            return false;
        };
        self.cursor = (slot_idx + 1) % RING_SLOTS;
        if msaa {
            ctx_resolve_subresource(&self.context, &self.slots[slot_idx], backbuffer, self.shared_format);
        } else {
            ctx_copy_resource(&self.context, &self.slots[slot_idx], backbuffer);
        }
        ctx_flush(&self.context);
        session.ctrl().publish_written(slot_idx, now_ns);
        session.signal_frame();
        true
    }
}

struct D3d12Ring {
    swapchain: usize,
    _d3d11_device: ComPtr,
    context: ComPtr,
    d3d11on12: ComPtr,
    wrapped: Vec<ComPtr>,
    slots: Vec<ComPtr>,
    handles: [u64; RING_SLOTS],
    adapter_luid: (u32, i32),
    format: DxgiFormat,
    shared_format: DxgiFormat,
    buffer_count: u32,
    cursor: usize,
}

unsafe impl Send for D3d12Ring {}

impl D3d12Ring {
    fn new(
        swapchain: *mut c_void,
        d3d12_device: &ComPtr,
        queue: &ComPtr,
        width: u32,
        height: u32,
        format: DxgiFormat,
        buffer_count: u32,
    ) -> Option<Self> {
        if d3d12_device_removed_reason(d3d12_device) < 0 {
            return None;
        }
        let (d3d11_device, context, d3d11on12) = d3d11on12_create_device(d3d12_device, queue)?;
        let mut wrapped = Vec::with_capacity(buffer_count as usize);
        for i in 0..buffer_count {
            let Some(bb12) = (unsafe { swapchain_backbuffer_at(swapchain, i, &IID_ID3D12_RESOURCE) }) else {
                wrapped.clear();
                ctx_flush(&context);
                return None;
            };
            let Some(res11) = d3d11on12_wrap_backbuffer(&d3d11on12, &bb12) else {
                drop(bb12);
                wrapped.clear();
                ctx_flush(&context);
                return None;
            };
            wrapped.push(res11);
        }
        let shared_format = strip_srgb(format);
        let mut slots = Vec::with_capacity(RING_SLOTS);
        let mut handles = [0u64; RING_SLOTS];
        for h in &mut handles {
            let Some((tex, raw_handle)) = create_shared_texture(&d3d11_device, width, height, shared_format) else {
                wrapped.clear();
                slots.clear();
                ctx_flush(&context);
                return None;
            };
            *h = raw_handle as usize as u64;
            slots.push(tex);
        }
        let adapter_luid = crate::com::d3d11_device_adapter_luid(&d3d11_device);
        Some(Self {
            swapchain: swapchain as usize,
            _d3d11_device: d3d11_device,
            context,
            d3d11on12,
            wrapped,
            slots,
            handles,
            adapter_luid,
            format,
            shared_format,
            buffer_count,
            cursor: 0,
        })
    }

    fn teardown(&mut self) {
        if !self.wrapped.is_empty() {
            self.wrapped.clear();
            ctx_flush(&self.context);
        }
        if !self.slots.is_empty() {
            self.slots.clear();
            ctx_flush(&self.context);
        }
    }

    fn capture(&mut self, session: &ControlSession, swapchain: *mut c_void, now_ns: u64) -> bool {
        let Some(idx) = (unsafe { swapchain3_current_backbuffer_index(swapchain) }) else {
            return false;
        };
        let Some(wrapped_bb) = self.wrapped.get(idx as usize) else {
            return false;
        };
        let Some(slot_idx) = session.ctrl().try_acquire_write(self.cursor) else {
            return false;
        };
        self.cursor = (slot_idx + 1) % RING_SLOTS;
        d3d11on12_acquire(&self.d3d11on12, wrapped_bb);
        ctx_copy_resource(&self.context, &self.slots[slot_idx], wrapped_bb);
        d3d11on12_release(&self.d3d11on12, wrapped_bb);
        ctx_flush(&self.context);
        session.ctrl().publish_written(slot_idx, now_ns);
        session.signal_frame();
        true
    }
}

impl Drop for D3d12Ring {
    fn drop(&mut self) {
        self.teardown();
    }
}

enum CaptureRing {
    D3d11(DxgiRing),
    D3d12(D3d12Ring),
}

impl CaptureRing {
    fn handles(&self) -> &[u64; RING_SLOTS] {
        match self {
            Self::D3d11(r) => &r.handles,
            Self::D3d12(r) => &r.handles,
        }
    }

    fn adapter_luid(&self) -> (u32, i32) {
        match self {
            Self::D3d11(r) => r.adapter_luid,
            Self::D3d12(r) => r.adapter_luid,
        }
    }

    fn api(&self) -> HookApi {
        match self {
            Self::D3d11(_) => HookApi::D3d1011,
            Self::D3d12(_) => HookApi::D3d12,
        }
    }

    fn shared_format(&self) -> DxgiFormat {
        match self {
            Self::D3d11(r) => r.shared_format,
            Self::D3d12(r) => r.shared_format,
        }
    }

    fn swapchain(&self) -> usize {
        match self {
            Self::D3d11(r) => r.swapchain,
            Self::D3d12(r) => r.swapchain,
        }
    }

    fn matches_backend(&self, backend: &SwapBackend) -> bool {
        match (self, backend) {
            (Self::D3d11(r), SwapBackend::D3d11 { format, .. }) => r.format == *format,
            (Self::D3d12(r), SwapBackend::D3d12 { format, buffer_count, .. }) => {
                r.format == *format && r.buffer_count == *buffer_count
            }
            _ => false,
        }
    }

    fn teardown(&mut self) {
        if let Self::D3d12(r) = self {
            r.teardown();
        }
    }
}

enum SwapBackend {
    D3d11 {
        device: ComPtr,
        backbuffer: ComPtr,
        width: u32,
        height: u32,
        format: DxgiFormat,
        msaa: bool,
    },
    D3d12 {
        device: ComPtr,
        queue: ComPtr,
        width: u32,
        height: u32,
        format: DxgiFormat,
        buffer_count: u32,
    },
}

impl SwapBackend {
    fn size(&self) -> (u32, u32) {
        match self {
            Self::D3d11 { width, height, .. } | Self::D3d12 { width, height, .. } => (*width, *height),
        }
    }

    fn build_ring(&self, swapchain: *mut c_void, width: u32, height: u32) -> Option<CaptureRing> {
        match self {
            Self::D3d11 { device, format, msaa, .. } => {
                DxgiRing::new(swapchain as usize, device, width, height, *format, *msaa).map(CaptureRing::D3d11)
            }
            Self::D3d12 { device, queue, format, buffer_count, .. } => {
                D3d12Ring::new(swapchain, device, queue, width, height, *format, *buffer_count).map(CaptureRing::D3d12)
            }
        }
    }
}

struct DxgiHookState {
    active_swapchain: usize,
    session_nonce: u64,
    debouncer: ResizeDebouncer,
    gate: FrameGate,
    ring: Option<CaptureRing>,
}

unsafe impl Send for DxgiHookState {}

fn clear_active_ring() {
    if !HAS_ACTIVE_RING.load(Ordering::Acquire) {
        return;
    }
    let mut guard = STATE.lock().unwrap();
    if let Some(st) = guard.as_mut()
        && let Some(mut ring) = st.ring.take()
    {
        ring.teardown();
        drop(ring);
        st.debouncer.reset();
    }
    HAS_ACTIVE_RING.store(false, Ordering::Release);
}

pub fn on_session_end() {
    clear_active_ring();
    QUEUE_STATE.lock().unwrap().clear();
}

pub fn d3d12_hooked() -> bool {
    D3D12_HOOKED.get().is_some()
}

fn identify_backend(swapchain: *mut c_void) -> Option<SwapBackend> {
    if let Some(device) = unsafe { swapchain_device_iid(swapchain, &IID_ID3D11_DEVICE) } {
        let backbuffer = unsafe { swapchain_backbuffer(swapchain) }?;
        let desc = tex_desc(&backbuffer);
        if !supported_format(desc.format) || desc.width < 2 || desc.height < 2 {
            return None;
        }
        return Some(SwapBackend::D3d11 {
            device,
            backbuffer,
            width: desc.width,
            height: desc.height,
            format: desc.format,
            msaa: desc.sample_desc.count > 1,
        });
    }
    if let Some(device) = unsafe { swapchain_device_iid(swapchain, &IID_ID3D12_DEVICE) } {
        let dev_ptr = device.as_ptr() as usize;
        if d3d12_device_removed_reason(&device) < 0 {
            QUEUE_STATE.lock().unwrap().evict_device(dev_ptr);
            clear_active_ring();
            return None;
        }
        let desc1 = unsafe { swapchain_desc1(swapchain) }?;
        if !supported_format(desc1.format) || desc1.width < 2 || desc1.height < 2 || desc1.buffer_count == 0 {
            return None;
        }
        let queue = QUEUE_STATE.lock().unwrap().lookup_device(dev_ptr)?;
        return Some(SwapBackend::D3d12 {
            device,
            queue,
            width: desc1.width,
            height: desc1.height,
            format: desc1.format,
            buffer_count: desc1.buffer_count,
        });
    }
    None
}

fn on_present(swapchain: *mut c_void, flags: u32) {
    if flags & DXGI_PRESENT_TEST != 0 || swapchain.is_null() {
        return;
    }
    let Some(session) = current_session() else {
        clear_active_ring();
        return;
    };
    if session.ctrl().host_alive.load(Ordering::Acquire) == 0 {
        clear_active_ring();
        return;
    }
    let Some((hwnd, is_core_window)) = (unsafe { swapchain_hwnd_info(swapchain) }) else { return };
    let target = session.target_hwnd();
    if target != 0 {
        let direct = hwnd as usize as u64 == target;
        let root_match = is_core_window && unsafe { GetAncestor(hwnd, GA_ROOT) } as usize as u64 == target;
        if !direct && !root_match {
            return;
        }
    }
    session.ctrl().swap_count.fetch_add(1, Ordering::Relaxed);
    if !session.is_host_active() {
        return;
    }
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return;
    }
    // Avoid GetBuffer, device lookup and queue discovery on unselected presents.
    let now_ns = qpc_now_ns();
    let interval_ns = session.interval_ns();
    {
        let Ok(state) = STATE.try_lock() else { return };
        if state.as_ref().is_some_and(|s| s.active_swapchain == swapchain as usize
            && s.session_nonce == session.nonce && s.ring.is_some()
            && s.gate.should_wait_next(now_ns, interval_ns)) { return; }
    }
    let Some(backend) = identify_backend(swapchain) else { return };
    let (w, h) = backend.size();

    let Ok(mut guard) = STATE.try_lock() else { return };
    if let Some(st) = guard.as_mut()
        && st.active_swapchain != swapchain as usize
    {
        if let Some(mut old) = st.ring.take() {
            old.teardown();
        }
        HAS_ACTIVE_RING.store(false, Ordering::Release);
        st.active_swapchain = swapchain as usize;
        st.debouncer.reset();
    }
    if guard.is_none() {
        *guard = Some(DxgiHookState {
            active_swapchain: swapchain as usize,
            session_nonce: 0,
            debouncer: ResizeDebouncer::new(),
            gate: FrameGate::new(),
            ring: None,
        });
    }
    let st = guard.as_mut().unwrap();
    if st.ring.as_ref().is_some_and(|r| !r.matches_backend(&backend)) {
        if let Some(mut old) = st.ring.take() {
            old.teardown();
        }
        HAS_ACTIVE_RING.store(false, Ordering::Release);
        st.debouncer.reset();
    }

    match st.debouncer.check((w, h), now_ns) {
        SizeAction::Skip => return,
        SizeAction::Rebuild(rw, rh) => {
            if let Some(mut old) = st.ring.take() {
                old.teardown();
            }
            HAS_ACTIVE_RING.store(false, Ordering::Release);
            let Some(ring) = backend.build_ring(swapchain, rw, rh) else { return };
            let generation = session.next_generation();
            session.publish_topology(
                generation,
                FrameKind::DxgiSharedHandle,
                ring.api(),
                rw,
                rh,
                ring.shared_format(),
                false,
                ring.adapter_luid(),
                ring.handles(),
            );
            st.ring = Some(ring);
            HAS_ACTIVE_RING.store(true, Ordering::Release);
            st.session_nonce = session.nonce;
            st.debouncer.commit((rw, rh));
            st.gate = FrameGate::new();
        }
        SizeAction::Ready => {
            if st.ring.is_none() {
                let Some(ring) = backend.build_ring(swapchain, w, h) else { return };
                let generation = session.next_generation();
                session.publish_topology(
                    generation,
                    FrameKind::DxgiSharedHandle,
                    ring.api(),
                    w,
                    h,
                    ring.shared_format(),
                    false,
                    ring.adapter_luid(),
                    ring.handles(),
                );
                st.ring = Some(ring);
                HAS_ACTIVE_RING.store(true, Ordering::Release);
                st.session_nonce = session.nonce;
                st.gate = FrameGate::new();
            } else if st.session_nonce != session.nonce {
                let Some(ring) = st.ring.as_ref() else { return };
                let generation = session.next_generation();
                session.publish_topology(
                    generation,
                    FrameKind::DxgiSharedHandle,
                    ring.api(),
                    w,
                    h,
                    ring.shared_format(),
                    false,
                    ring.adapter_luid(),
                    ring.handles(),
                );
                st.session_nonce = session.nonce;
                st.gate = FrameGate::new();
            }
        }
    }

    if st.gate.should_wait_next(now_ns, interval_ns) {
        return;
    }
    let captured = match st.ring.as_mut() {
        Some(CaptureRing::D3d11(ring)) => {
            let SwapBackend::D3d11 { backbuffer, msaa, .. } = &backend else { return };
            ring.capture(&session, backbuffer, *msaa, now_ns)
        }
        Some(CaptureRing::D3d12(ring)) => ring.capture(&session, swapchain, now_ns),
        None => false,
    };
    if captured {
        st.gate.mark_captured(now_ns, interval_ns);
    }
}

struct PresentGuard;

impl PresentGuard {
    fn enter(swapchain: *mut c_void, flags: u32) -> Self {
        let depth = DXGI_DEPTH.with(|d| {
            let v = d.get();
            d.set(v + 1);
            v
        });
        if depth == 0 {
            on_present(swapchain, flags);
        }
        Self
    }
}

impl Drop for PresentGuard {
    fn drop(&mut self) {
        DXGI_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

fn teardown_for_resize(swapchain: *mut c_void) {
    if swapchain.is_null() {
        return;
    }
    let sc_ptr = swapchain as usize;
    let mut guard = STATE.lock().unwrap();
    if let Some(st) = guard.as_mut() {
        let is_d3d12 = matches!(st.ring, Some(CaptureRing::D3d12(_)));
        let matches = st.active_swapchain == sc_ptr
            || st.ring.as_ref().is_some_and(|r| r.swapchain() == sc_ptr);
        if matches || is_d3d12 {
            if let Some(mut ring) = st.ring.take() {
                ring.teardown();
                drop(ring);
            }
            HAS_ACTIVE_RING.store(false, Ordering::Release);
        }
    }
}

unsafe extern "system" fn detour_present(swapchain: *mut c_void, sync: u32, flags: u32) -> HRESULT {
    let _guard = PresentGuard::enter(swapchain, flags);
    let orig: FnPresent = unsafe { std::mem::transmute(*ORIG_PRESENT.get().unwrap()) };
    unsafe { orig(swapchain, sync, flags) }
}

unsafe extern "system" fn detour_present1(swapchain: *mut c_void, sync: u32, flags: u32, params: *const c_void) -> HRESULT {
    let _guard = PresentGuard::enter(swapchain, flags);
    let orig: FnPresent1 = unsafe { std::mem::transmute(*ORIG_PRESENT1.get().unwrap()) };
    unsafe { orig(swapchain, sync, flags, params) }
}

unsafe extern "system" fn detour_resize_buffers(
    swapchain: *mut c_void,
    count: u32,
    width: u32,
    height: u32,
    format: DxgiFormat,
    flags: u32,
) -> HRESULT {
    teardown_for_resize(swapchain);
    let orig: FnResizeBuffers = unsafe { std::mem::transmute(*ORIG_RESIZE_BUFFERS.get().unwrap()) };
    unsafe { orig(swapchain, count, width, height, format, flags) }
}

unsafe extern "system" fn detour_resize_buffers1(
    swapchain: *mut c_void,
    count: u32,
    width: u32,
    height: u32,
    format: DxgiFormat,
    flags: u32,
    creation_node_mask: *const u32,
    present_queue: *const *mut c_void,
) -> HRESULT {
    teardown_for_resize(swapchain);
    let orig: FnResizeBuffers1 = unsafe { std::mem::transmute(*ORIG_RESIZE_BUFFERS1.get().unwrap()) };
    unsafe { orig(swapchain, count, width, height, format, flags, creation_node_mask, present_queue) }
}

unsafe extern "system" fn detour_execute_command_lists(
    queue: *mut c_void,
    num_command_lists: u32,
    command_lists: *const *mut c_void,
) {
    if !queue.is_null() {
        let q_ptr = queue as usize;
        let seen = QUEUE_STATE.lock().unwrap().contains_and_touch(q_ptr);
        if !seen {
            let desc = unsafe { d3d12_queue_desc(queue) };
            if desc.r#type == D3D12_COMMAND_LIST_TYPE_DIRECT
                && let Some(dev) = (unsafe { d3d12_queue_device(queue) })
                && let Some(q_ref) = (unsafe { ComPtr::add_ref_from_raw(queue) })
            {
                let dev_ptr = dev.as_ptr() as usize;
                drop(dev);
                QUEUE_STATE.lock().unwrap().insert_mru(dev_ptr, q_ref);
            }
        }
    }
    let orig: FnExecuteCommandLists = unsafe { std::mem::transmute(*ORIG_EXECUTE_COMMAND_LISTS.get().unwrap()) };
    unsafe { orig(queue, num_command_lists, command_lists) }
}

fn hook_d3d12_queue(queue: &ComPtr) -> bool {
    if D3D12_HOOKED.get().is_some() {
        return true;
    }
    let exec_addr = unsafe { vtbl_addr(queue.as_ptr(), SLOT_D3D12_QUEUE_EXECUTE_COMMAND_LISTS) };
    unsafe {
        if let Ok(orig) = MinHook::create_hook(exec_addr, detour_execute_command_lists as *mut c_void) {
            let _ = ORIG_EXECUTE_COMMAND_LISTS.set(orig as usize);
            let _ = MinHook::enable_all_hooks();
            let _ = D3D12_HOOKED.set(());
            return true;
        }
    }
    false
}

fn try_install_d3d12_hook_locked() -> bool {
    if D3D12_HOOKED.get().is_some() {
        return true;
    }
    if !module_loaded("d3d12.dll") {
        return false;
    }
    let Some(dev) = create_d3d12_device() else { return false };
    let Some(queue) = create_d3d12_command_queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT) else { return false };
    hook_d3d12_queue(&queue)
}

fn install_swapchain_hooks(swap: &ComPtr) -> bool {
    let sc1 = swap.query_interface(&IID_IDXGI_SWAP_CHAIN1);
    let sc3 = swap.query_interface(&IID_IDXGI_SWAP_CHAIN3);
    let p_addr = unsafe { vtbl_addr(swap.as_ptr(), SLOT_SWAP_PRESENT) };
    let r_addr = unsafe { vtbl_addr(swap.as_ptr(), SLOT_SWAP_RESIZE_BUFFERS) };
    let p1_addr = sc1.as_ref().map(|s| unsafe { vtbl_addr(s.as_ptr(), SLOT_SWAP1_PRESENT1) });
    let r1_addr = sc3.as_ref().map(|s| unsafe { vtbl_addr(s.as_ptr(), SLOT_SWAP3_RESIZE_BUFFERS1) });

    let mut ok = false;
    unsafe {
        if let Ok(orig) = MinHook::create_hook(p_addr, detour_present as *mut c_void) {
            let _ = ORIG_PRESENT.set(orig as usize);
            ok = true;
        }
        if let Ok(orig) = MinHook::create_hook(r_addr, detour_resize_buffers as *mut c_void) {
            let _ = ORIG_RESIZE_BUFFERS.set(orig as usize);
        }
        if let Some(addr) = p1_addr
            && let Ok(orig) = MinHook::create_hook(addr, detour_present1 as *mut c_void)
        {
            let _ = ORIG_PRESENT1.set(orig as usize);
        }
        if let Some(addr) = r1_addr
            && let Ok(orig) = MinHook::create_hook(addr, detour_resize_buffers1 as *mut c_void)
        {
            let _ = ORIG_RESIZE_BUFFERS1.set(orig as usize);
        }
        if ok {
            let _ = MinHook::enable_all_hooks();
            let _ = DXGI_HOOKED.set(());
        }
    }
    ok
}

fn try_install_dxgi_hooks_locked() -> bool {
    if DXGI_HOOKED.get().is_some() {
        return true;
    }
    let has_dxgi = module_loaded("dxgi.dll");
    let has_d3d11 = module_loaded("d3d11.dll");
    let has_d3d12 = module_loaded("d3d12.dll");
    if !has_dxgi || (!has_d3d11 && !has_d3d12) {
        return false;
    }

    let class = to_wide_null("STATIC");
    let title = to_wide_null("sf_dxgi_probe");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr() as PCWSTR,
            title.as_ptr() as PCWSTR,
            WS_POPUP,
            0,
            0,
            64,
            64,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return false;
    }

    let mut installed = false;
    if has_d3d11
        && let Some((swap, _dev)) = create_dummy_swapchain(hwnd)
    {
        installed = install_swapchain_hooks(&swap);
    }
    if !installed
        && has_d3d12
        && let Some((swap, _dev, queue)) = create_dummy_d3d12_swapchain(hwnd)
    {
        installed = install_swapchain_hooks(&swap);
        if installed {
            let _ = hook_d3d12_queue(&queue);
        }
    }

    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    installed
}

pub fn try_install_hooks() -> bool {
    let _lock = DXGI_INSTALL_LOCK.lock().unwrap();
    let dxgi_ok = try_install_dxgi_hooks_locked();
    let d3d12_ok = if module_loaded("d3d12.dll") {
        try_install_d3d12_hook_locked()
    } else {
        true
    };
    dxgi_ok && d3d12_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_srgb_normalizes_gamma_formats_for_video_processor() {
        assert_eq!(strip_srgb(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(strip_srgb(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB), DXGI_FORMAT_B8G8R8A8_UNORM);
        assert_eq!(strip_srgb(DXGI_FORMAT_R10G10B10A2_UNORM), DXGI_FORMAT_R10G10B10A2_UNORM);
        assert!(supported_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB));
        assert!(supported_format(DXGI_FORMAT_B8G8R8A8_UNORM));
    }

    #[test]
    fn queue_tracker_tracks_mru_evicts_and_clears() {
        let Some(dev) = create_d3d12_device() else {
            return eprintln!("skipped, no D3D12 hardware");
        };
        let mut tracker = QueueTracker::new();
        let q1 = create_d3d12_command_queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let q2 = create_d3d12_command_queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let d_ptr = dev.as_ptr() as usize;

        tracker.insert_mru(d_ptr, q1.clone());
        tracker.insert_mru(d_ptr, q2.clone());
        assert_eq!(tracker.lookup_device(d_ptr).unwrap().as_ptr(), q2.as_ptr());

        assert!(tracker.contains_and_touch(q1.as_ptr() as usize));
        assert_eq!(tracker.lookup_device(d_ptr).unwrap().as_ptr(), q1.as_ptr());

        for _ in 0..MAX_TRACKED_QUEUES {
            let qn = create_d3d12_command_queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            tracker.insert_mru(d_ptr + 1, qn);
        }
        assert!(tracker.lookup_device(d_ptr).is_none());
        tracker.evict_device(d_ptr + 1);
        assert!(tracker.lookup_device(d_ptr + 1).is_none());
        tracker.clear();
        assert_eq!(tracker.len, 0);
    }
}
