//! Shared memory protocol and lock-free ring state machine between SlimFrames and the hook DLL.

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

pub const RING_SLOTS: usize = 4;
pub const BOOT_MAGIC: u32 = 0x5346_4842;
pub const CTRL_MAGIC: u32 = 0x5346_4843;
pub const IPC_VERSION: u32 = 3;
pub const WM_HOOK_UNHOOK: u32 = 0x0400 + 432;
pub const MAX_HOOK_WIDTH: u32 = 7680;
pub const MAX_HOOK_HEIGHT: u32 = 4320;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotState {
    Free = 0,
    Writing = 1,
    Ready = 2,
    Reading = 3,
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    None = 0,
    DxgiSharedHandle = 1,
    ShmemBgra = 2,
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GlBackend {
    #[default]
    Auto = 0,
    Interop = 1,
    Pbo = 2,
}

impl GlBackend {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Interop,
            2 => Self::Pbo,
            _ => Self::Auto,
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HookApi {
    #[default]
    Unknown = 0,
    OpenGlInterop = 1,
    OpenGlPbo = 2,
    D3d1011 = 3,
    D3d12 = 4,
}

#[repr(C)]
pub struct HookBootBlock {
    pub magic: u32,
    pub version: u32,
    pub seq: AtomicU64,
    pub nonce: AtomicU64,
    pub active: AtomicU32,
    pub stop: AtomicU32,
    pub fps: AtomicU32,
    pub gl_backend: AtomicU32,
    pub target_hwnd: AtomicU64,
}

impl HookBootBlock {
    pub fn init(&mut self, nonce: u64, target_hwnd: u64, fps: u32, gl_backend: GlBackend, active: bool) {
        self.magic = BOOT_MAGIC;
        self.version = IPC_VERSION;
        self.nonce.store(nonce, Ordering::Relaxed);
        self.active.store(u32::from(active), Ordering::Relaxed);
        self.stop.store(0, Ordering::Relaxed);
        self.fps.store(fps.max(1), Ordering::Relaxed);
        self.gl_backend.store(gl_backend as u32, Ordering::Relaxed);
        self.target_hwnd.store(target_hwnd, Ordering::Relaxed);
        self.seq.store(1, Ordering::Release);
    }

    pub fn update_session(&self, nonce: u64, target_hwnd: u64, fps: u32, gl_backend: GlBackend, active: bool) {
        self.nonce.store(nonce, Ordering::Relaxed);
        self.active.store(u32::from(active), Ordering::Relaxed);
        self.stop.store(0, Ordering::Relaxed);
        self.fps.store(fps.max(1), Ordering::Relaxed);
        self.gl_backend.store(gl_backend as u32, Ordering::Relaxed);
        self.target_hwnd.store(target_hwnd, Ordering::Relaxed);
        self.seq.fetch_add(1, Ordering::Release);
    }
}

#[repr(C)]
pub struct HookControlBlock {
    pub magic: u32,
    pub version: u32,
    pub host_alive: AtomicU32,
    pub active: AtomicU32,
    pub gl_backend: AtomicU32,
    /// Optional transfer height. Uses existing zeroed IPC v3 padding for old hosts.
    pub transfer_height: AtomicU32,
    pub target_hwnd: AtomicU64,
    pub interval_ns: AtomicU64,
    pub generation: AtomicU32,
    pub kind: AtomicU32,
    pub api_used: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub dxgi_format: AtomicU32,
    pub flip_y: AtomicU32,
    pub _pad1: u32,
    pub slot_state: [AtomicU32; RING_SLOTS],
    pub slot_handles: [AtomicU64; RING_SLOTS],
    pub slot_pts_qpc: [AtomicU64; RING_SLOTS],
    pub swap_count: AtomicU64,
    pub adapter_luid_low: AtomicU32,
    pub adapter_luid_high: AtomicI32,
}

impl HookControlBlock {
    pub fn init(&mut self, target_hwnd: u64, fps: u32, gl_backend: GlBackend, active: bool) {
        self.magic = CTRL_MAGIC;
        self.version = IPC_VERSION;
        self.active.store(u32::from(active), Ordering::Relaxed);
        self.gl_backend.store(gl_backend as u32, Ordering::Relaxed);
        self.target_hwnd.store(target_hwnd, Ordering::Relaxed);
        self.transfer_height.store(0, Ordering::Relaxed);
        self.interval_ns.store(frame_interval_ns(fps), Ordering::Relaxed);
        self.generation.store(0, Ordering::Relaxed);
        self.kind.store(FrameKind::None as u32, Ordering::Relaxed);
        self.api_used.store(HookApi::Unknown as u32, Ordering::Relaxed);
        self.width.store(0, Ordering::Relaxed);
        self.height.store(0, Ordering::Relaxed);
        self.dxgi_format.store(0, Ordering::Relaxed);
        self.flip_y.store(0, Ordering::Relaxed);
        self.swap_count.store(0, Ordering::Relaxed);
        self.adapter_luid_low.store(0, Ordering::Relaxed);
        self.adapter_luid_high.store(0, Ordering::Relaxed);
        for i in 0..RING_SLOTS {
            self.slot_state[i].store(SlotState::Free as u32, Ordering::Relaxed);
            self.slot_handles[i].store(0, Ordering::Relaxed);
            self.slot_pts_qpc[i].store(0, Ordering::Relaxed);
        }
        self.host_alive.store(1, Ordering::Release);
    }

    pub fn is_valid(&self) -> bool {
        self.magic == CTRL_MAGIC && self.version == IPC_VERSION
    }

    pub fn clear_slots(&self) {
        for i in 0..RING_SLOTS {
            self.slot_state[i].store(SlotState::Free as u32, Ordering::Release);
            self.slot_handles[i].store(0, Ordering::Relaxed);
            self.slot_pts_qpc[i].store(0, Ordering::Relaxed);
        }
    }

    /// Acquires a free ring slot starting near `hint` and moves it to `Writing`.
    pub fn try_acquire_write(&self, hint: usize) -> Option<usize> {
        for off in 0..RING_SLOTS {
            let idx = (hint + off) % RING_SLOTS;
            if self.slot_state[idx]
                .compare_exchange(SlotState::Free as u32, SlotState::Writing as u32, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(idx);
            }
        }
        None
    }

    pub fn publish_written(&self, slot: usize, pts_qpc: u64) {
        self.slot_pts_qpc[slot].store(pts_qpc, Ordering::Relaxed);
        self.slot_state[slot].store(SlotState::Ready as u32, Ordering::Release);
    }

    pub fn cancel_write(&self, slot: usize) {
        self.slot_state[slot].store(SlotState::Free as u32, Ordering::Release);
    }

    /// Claims the newest `Ready` slot as `Reading` and drops any older unconsumed `Ready` slots back to `Free`.
    pub fn try_acquire_latest_ready(&self) -> Option<(usize, u64)> {
        let mut best: Option<(usize, u64)> = None;
        for idx in 0..RING_SLOTS {
            if self.slot_state[idx].load(Ordering::Acquire) == SlotState::Ready as u32 {
                let pts = self.slot_pts_qpc[idx].load(Ordering::Relaxed);
                if best.is_none_or(|(_, best_pts)| pts >= best_pts) {
                    best = Some((idx, pts));
                }
            }
        }
        let (target, _) = best?;
        if self.slot_state[target]
            .compare_exchange(SlotState::Ready as u32, SlotState::Reading as u32, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let pts = self.slot_pts_qpc[target].load(Ordering::Relaxed);
        for idx in 0..RING_SLOTS {
            // A producer may have published a newer slot since the scan.
            if idx != target && self.slot_state[idx].load(Ordering::Acquire) == SlotState::Ready as u32
                && self.slot_pts_qpc[idx].load(Ordering::Relaxed) <= pts {
                let _ = self.slot_state[idx].compare_exchange(
                    SlotState::Ready as u32,
                    SlotState::Free as u32,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        Some((target, pts))
    }

    pub fn mark_free(&self, slot: usize) {
        // A late query completion from an old generation must never erase a
        // newly published or currently written slot.
        let _ = self.slot_state[slot].compare_exchange(
            SlotState::Reading as u32, SlotState::Free as u32, Ordering::AcqRel, Ordering::Acquire,
        );
    }
}

pub fn frame_interval_ns(fps: u32) -> u64 {
    1_000_000_000 / u64::from(fps.max(1))
}

pub fn shm_slot_bytes(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_HOOK_WIDTH || height > MAX_HOOK_HEIGHT {
        return None;
    }
    usize::try_from(width).ok()?.checked_mul(usize::try_from(height).ok()?)?.checked_mul(4)
}

pub fn shm_total_bytes(width: u32, height: u32) -> Option<usize> {
    shm_slot_bytes(width, height)?.checked_mul(RING_SLOTS)
}

pub fn boot_name(pid: u32) -> String {
    format!("Local\\slimframes-hook-boot-{pid}")
}

pub fn guard_name(pid: u32) -> String {
    format!("Local\\slimframes-hook-guard-{pid}")
}

pub fn wake_name(pid: u32) -> String {
    format!("Local\\slimframes-hook-wake-{pid}")
}

pub fn ctrl_name(pid: u32, nonce: u64) -> String {
    format!("Local\\slimframes-hook-ctrl-{pid}-{nonce:016x}")
}

pub fn frame_event_name(pid: u32, nonce: u64) -> String {
    format!("Local\\slimframes-hook-frame-{pid}-{nonce:016x}")
}

pub fn shm_name(pid: u32, nonce: u64, generation: u32) -> String {
    format!("Local\\slimframes-hook-shm-{pid}-{nonce:016x}-{generation}")
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    const _: () = assert!(size_of::<HookBootBlock>() == 48);
    const _: () = assert!(size_of::<HookControlBlock>() == 168);
    const _: () = assert!(align_of::<HookControlBlock>() == 8);

    fn zeroed_ctrl() -> HookControlBlock {
        // Safe because all integer and atomic fields accept zero bit patterns cleanly before init.
        let mut blk: HookControlBlock = unsafe { std::mem::zeroed() };
        blk.init(123, 60, GlBackend::Auto, true);
        blk
    }

    #[test]
    fn ring_slot_state_machine_claims_latest_ready_and_frees_older() {
        let ctrl = zeroed_ctrl();
        assert!(ctrl.is_valid());
        let s0 = ctrl.try_acquire_write(0).unwrap();
        let s1 = ctrl.try_acquire_write(1).unwrap();
        assert_eq!((s0, s1), (0, 1));
        ctrl.publish_written(s0, 100);
        ctrl.publish_written(s1, 200);

        let picked = ctrl.try_acquire_latest_ready().unwrap();
        assert_eq!(picked, (s1, 200));
        assert_eq!(ctrl.slot_state[s0].load(Ordering::Acquire), SlotState::Free as u32);
        assert_eq!(ctrl.slot_state[s1].load(Ordering::Acquire), SlotState::Reading as u32);

        ctrl.mark_free(s1);
        assert_eq!(ctrl.slot_state[s1].load(Ordering::Acquire), SlotState::Free as u32);
    }

    #[test]
    fn late_gpu_completion_does_not_clobber_the_next_generation() {
        let ctrl = zeroed_ctrl();
        let slot = ctrl.try_acquire_write(0).unwrap();
        ctrl.mark_free(slot);
        assert_eq!(ctrl.slot_state[slot].load(Ordering::Acquire), SlotState::Writing as u32);
        ctrl.publish_written(slot, 12);
        ctrl.mark_free(slot);
        assert_eq!(ctrl.try_acquire_latest_ready(), Some((slot, 12)));
    }

    #[test]
    fn boot_update_increments_sequence_for_reconnect() {
        // Safe because all fields are integers or atomics initialized via `init`.
        let mut boot: HookBootBlock = unsafe { std::mem::zeroed() };
        boot.init(11, 22, 60, GlBackend::Interop, true);
        assert_eq!(boot.seq.load(Ordering::Acquire), 1);
        boot.update_session(99, 44, 120, GlBackend::Pbo, false);
        assert_eq!(boot.seq.load(Ordering::Acquire), 2);
        assert_eq!(boot.nonce.load(Ordering::Acquire), 99);
        assert_eq!(boot.active.load(Ordering::Acquire), 0);
        assert_eq!(boot.fps.load(Ordering::Acquire), 120);
    }

    #[test]
    fn shm_bounds_reject_zero_and_oversized_dimensions() {
        assert_eq!(shm_total_bytes(0, 1080), None);
        assert_eq!(shm_total_bytes(1920, 0), None);
        assert_eq!(shm_total_bytes(8000, 4320), None);
        assert_eq!(shm_total_bytes(1920, 1080), Some(1920 * 1080 * 4 * RING_SLOTS));
    }
}
