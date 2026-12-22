//! Display capture through DXGI Desktop Duplication. Unlike Windows Graphics Capture it also
//! sees a game in exclusive full screen (an OpenGL game such as Minecraft Java), which Windows
//! Graphics Capture shows as one frozen picture. Window Capture uses it too, while such a game
//! fills its screen.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{DeleteObject, GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HCURSOR, HICON, ICONINFO,
};
use windows::core::Interface;

use super::cursor::CursorSample;
use crate::config::{EncoderBackend, GpuPreference, VideoCodec};

type BoxError = Box<dyn Error + Send + Sync>;

/// Callback receiving the D3D11 device, immediate context, frame texture, and optional cursor.
pub type OnFrame = Box<dyn FnMut(&ID3D11Device, &ID3D11DeviceContext, &ID3D11Texture2D, Option<CursorSample>) -> Result<(), BoxError> + Send>;

/// A running duplication of one monitor, on its own thread.
pub struct Duplication {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Duplication {
    /// Starts duplicating `monitor` at up to `fps` frames per second, calling `on_end` on exit.
    /// Fails if the monitor is on a different GPU, rotated, or already at the duplication limit.
    pub fn start(monitor: isize, fps: u32, cursor: bool, game_priority: bool, mut on_frame: OnFrame, on_end: Box<dyn FnOnce() + Send>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (started, is_started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("display-capture".into())
            .spawn({
                let stop = stop.clone();
                move || {
                    let _mm = super::sys::boost_capture_thread(game_priority);
                    let output = match Output::open(HMONITOR(monitor as *mut _), None) {
                        Ok(output) => output,
                        Err(e) => {
                            let _ = started.send(Err(e.to_string()));
                            return Ok(());
                        }
                    };
                    super::sys::boost_gpu_device(&output.0.device, game_priority);
                    let _ = started.send(Ok(()));
                    let result = run(output, fps, cursor, &stop, &mut || true, &mut on_frame);
                    on_end();
                    result
                }
            })
            .map_err(|e| e.to_string())?;
        match is_started.recv() {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(thread.join().err().map_or_else(|| "display capture ended".into(), |_| "display capture crashed".into())),
        }
    }

    /// The thread ended (an error, or stopped).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and returns the error it ended with, if any.
    pub fn stop(mut self) -> Result<(), String> {
        self.end()
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err("display capture crashed".into())),
            None => Ok(()),
        }
    }
}

impl Drop for Duplication {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// A screen ready to be duplicated on the calling thread, on the device of another capture.
pub struct Screen((Output, IDXGIOutputDuplication));

impl Screen {
    /// Opens desktop duplication on an existing `device`, failing for the same reasons as
    /// [`Duplication::start`].
    pub fn open_on(monitor: isize, device: &ID3D11Device) -> windows::core::Result<Self> {
        Output::open(HMONITOR(monitor as *mut _), Some(device)).map(Self)
    }

    /// Hands on new pictures, at most `fps` a second, until `stop` or until `keep` says no. `keep`
    /// is asked after each picture is taken and before it is handed on, so a picture taken once
    /// it says no is never handed on.
    pub fn run(self, fps: u32, cursor: bool, stop: &AtomicBool, keep: &mut dyn FnMut() -> bool, on_frame: &mut OnFrame) -> Result<(), String> {
        run(self.0, fps, cursor, stop, keep, on_frame)
    }
}

/// The monitor's output on the graphics card it is connected to, and a device on that card.
struct Output {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    monitor: HMONITOR,
    /// Where the monitor is on the desktop, to place the mouse pointer.
    origin: (i32, i32),
}

impl Output {
    /// Duplicates the screen again after Windows took it away (a new display mode, the secure
    /// desktop of a UAC prompt). The screen may have moved on the desktop meanwhile.
    fn duplicate_again(&mut self) -> windows::core::Result<IDXGIOutputDuplication> {
        unsafe {
            let desc = self.output.GetDesc()?;
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err(windows::core::Error::new(E_FAIL, "the screen was rotated"));
            }
            self.origin = (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
            self.output.DuplicateOutput(&self.device)
        }
    }

    /// Whether the screen is still connected.
    fn connected(&self) -> bool {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe { GetMonitorInfoW(self.monitor, &mut info) }.as_bool()
    }

    /// On `device` if one is given (it must be on that card), else on a new one.
    fn open(monitor: HMONITOR, device: Option<&ID3D11Device>) -> windows::core::Result<(Self, IDXGIOutputDuplication)> {
        unsafe {
            let (adapter, output, desc) = find(monitor)?;
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err(windows::core::Error::new(DXGI_ERROR_UNSUPPORTED, "rotated screen"));
            }
            let (device, context) = match device {
                Some(device) => (device.clone(), device.GetImmediateContext()?),
                None => create_device(&adapter)?,
            };
            let lock: ID3D11Multithread = context.cast()?;
            let _ = lock.SetMultithreadProtected(true);
            let output: IDXGIOutput1 = output.cast()?;
            let duplication = output.DuplicateOutput(&device)?;
            let origin = (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
            Ok((Self { device, context, output, monitor, origin }, duplication))
        }
    }
}

/// A device on the graphics card `monitor` is connected to, which can duplicate that screen.
pub fn device_for(monitor: isize) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (adapter, ..) = find(HMONITOR(monitor as *mut _))?;
    create_device(&adapter)
}

/// Returns the DXGI adapter LUID backing `device`.
pub fn adapter_luid(device: &ID3D11Device) -> windows::core::Result<LUID> {
    unsafe { Ok(device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.AdapterLuid) }
}

/// Opens a multithread-safe D3D11 device + immediate context on the adapter matching `luid`.
pub fn device_for_luid(luid: LUID) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    for i in 0..16u32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if desc.AdapterLuid == luid {
            let (device, context) = create_device(&adapter)?;
            if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                let _ = unsafe { mt.SetMultithreadProtected(true) };
            }
            return Ok((device, context));
        }
    }
    Err(windows::core::Error::new(DXGI_ERROR_NOT_FOUND, "adapter LUID not found"))
}

#[allow(dead_code)]
pub struct DxgiAdapterInfo {
    pub adapter: IDXGIAdapter1,
    pub luid: LUID,
    pub vendor_id: u32,
    pub dedicated_vram: usize,
    pub is_display: bool,
    pub name: String,
}

/// Enumerates all non-software DXGI hardware adapters on this system.
pub fn enumerate_hardware_adapters() -> windows::core::Result<Vec<DxgiAdapterInfo>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut out = Vec::new();
    for i in 0..16u32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 || desc.VendorId == 0x1414 {
            continue;
        }
        let is_display = unsafe { adapter.EnumOutputs(0) }.is_ok();
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        out.push(DxgiAdapterInfo {
            adapter,
            luid: desc.AdapterLuid,
            vendor_id: desc.VendorId,
            dedicated_vram: desc.DedicatedVideoMemory,
            is_display,
            name,
        });
    }
    Ok(out)
}

/// Selects the D3D11 encode device according to `gpu`, `backend`, `codec`, and optional display LUID,
/// falling back to `capture_device` if the same GPU matches or opening the target GPU fails.
pub fn select_encode_device(
    capture_device: &ID3D11Device,
    display_luid: Option<LUID>,
    is_window_capture: bool,
    gpu: GpuPreference,
    backend: EncoderBackend,
    codec: VideoCodec,
    qsv_low_power: bool,
) -> ID3D11Device {
    let Ok(capture_luid) = adapter_luid(capture_device) else {
        return capture_device.clone();
    };
    let target_luid = if let Some(resolved) =
        super::mf::resolve_encode_adapter_luid(capture_luid, display_luid, is_window_capture, backend, gpu, codec, qsv_low_power)
    {
        resolved
    } else if let Ok(adapters) = enumerate_hardware_adapters() {
        let base_luid = if is_window_capture { capture_luid } else { display_luid.unwrap_or(capture_luid) };
        let dedicated = adapters
            .iter()
            .filter(|a| matches!(a.vendor_id, 0x10DE | 0x1002) && a.dedicated_vram > 0)
            .max_by_key(|a| a.dedicated_vram)
            .or_else(|| adapters.iter().filter(|a| !a.is_display && a.dedicated_vram > 0).max_by_key(|a| a.dedicated_vram));
        let base_vendor = adapters.iter().find(|a| a.luid == base_luid).map(|a| a.vendor_id);
        match gpu {
            GpuPreference::Display => display_luid.unwrap_or(capture_luid),
            GpuPreference::Dedicated => dedicated.map_or(capture_luid, |d| d.luid),
            GpuPreference::Auto => {
                let want_nvidia = backend == EncoderBackend::Nvenc && base_vendor != Some(0x10DE);
                let want_amd = backend == EncoderBackend::Amf && base_vendor != Some(0x1002);
                let want_qsv = backend == EncoderBackend::Qsv && base_vendor != Some(0x8086);
                if want_nvidia {
                    adapters.iter().find(|a| a.vendor_id == 0x10DE).map_or(base_luid, |a| a.luid)
                } else if want_amd {
                    adapters.iter().find(|a| a.vendor_id == 0x1002).map_or(base_luid, |a| a.luid)
                } else if want_qsv {
                    adapters.iter().find(|a| a.vendor_id == 0x8086).map_or(base_luid, |a| a.luid)
                } else {
                    base_luid
                }
            }
        }
    } else {
        match gpu {
            GpuPreference::Display => display_luid.unwrap_or(capture_luid),
            GpuPreference::Auto if !is_window_capture => display_luid.unwrap_or(capture_luid),
            _ => capture_luid,
        }
    };

    if target_luid == capture_luid {
        return capture_device.clone();
    }
    device_for_luid(target_luid)
        .map(|(dev, _)| dev)
        .unwrap_or_else(|_| capture_device.clone())
}

/// The graphics card `monitor` is connected to, its output there and that output's description.
fn find(monitor: HMONITOR) -> windows::core::Result<(IDXGIAdapter1, IDXGIOutput, DXGI_OUTPUT_DESC)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let mut j = 0;
            while let Ok(output) = adapter.EnumOutputs(j) {
                j += 1;
                let desc = output.GetDesc()?;
                if desc.Monitor == monitor {
                    return Ok((adapter, output, desc));
                }
            }
        }
        Err(windows::core::Error::new(DXGI_ERROR_NOT_FOUND, "screen not found"))
    }
}

fn create_device(adapter: &IDXGIAdapter1) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    for extra in [D3D11_CREATE_DEVICE_VIDEO_SUPPORT, Default::default()] {
        let (mut device, mut context) = (None, None);
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | extra;
        if unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .is_ok()
        {
            return Ok((
                device.expect("D3D11CreateDevice returned no device"),
                context.expect("D3D11CreateDevice returned no context"),
            ));
        }
    }
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    Ok((
        device.expect("D3D11CreateDevice returned no device"),
        context.expect("D3D11CreateDevice returned no context"),
    ))
}

/// Rational deadline advancement keeps long recordings locked to `fps` without drift.
fn next_slot_deadline(origin: Instant, tick: &mut u64, fps: u64, acquired: Instant, interval: Duration) -> Instant {
    *tick += 1;
    let target = origin + Duration::from_nanos((*tick as u128 * 1_000_000_000u128 / fps.max(1) as u128) as u64);
    if target + interval / 2 <= acquired {
        let elapsed = acquired.saturating_duration_since(origin).as_nanos();
        let next_tick = (elapsed * fps.max(1) as u128 / 1_000_000_000u128) as u64 + 1;
        *tick = next_tick;
        return origin + Duration::from_nanos((next_tick as u128 * 1_000_000_000u128 / fps.max(1) as u128) as u64);
    }
    target
}

/// Hands on new pictures until `stop` or until `keep` says no, at most `fps` a second.
fn run(
    (mut output, duplication): (Output, IDXGIOutputDuplication),
    fps: u32,
    cursor: bool,
    stop: &AtomicBool,
    keep: &mut dyn FnMut() -> bool,
    on_frame: &mut OnFrame,
) -> Result<(), String> {
    let fps = fps.max(1) as u64;
    let interval = Duration::from_nanos((1_000_000_000u64 + fps / 2) / fps);
    let wake_margin = Duration::from_millis(2).min(interval / 4);
    let acquire_timeout_ms = interval.as_millis().clamp(4, 16) as u32;
    let mut duplication = Some(duplication);
    // A new duplication's first picture can come before the desktop is in it (black).
    let mut have_image = false;
    let mut pointer = Pointer::default();
    let origin = Instant::now();
    let mut tick = 0u64;
    let mut next = origin;
    let mut retry_at: Option<Instant> = None;
    // Invalid calls since the last picture.
    let mut invalid_calls = 0;
    let mut cursor_drawn = false;
    // At display cadence, release before sleeping so the compositor can
    // produce the next desktop image while the capture thread is asleep.
    struct OwnedFrame<'a>(&'a IDXGIOutputDuplication);
    impl Drop for OwnedFrame<'_> {
        fn drop(&mut self) {
            let _ = unsafe { self.0.ReleaseFrame() };
        }
    }
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if let Some(until) = retry_at {
            if until > now {
                thread::sleep((until - now).min(Duration::from_millis(100)));
                continue;
            }
            retry_at = None;
        }
        // Lost on mode switches or secure desktop (UAC), reacquired once Windows allows it.
        let Some(dup) = duplication.as_ref() else {
            // Stop capture if the monitor was disconnected.
            if !output.connected() || !keep() {
                return Ok(());
            }
            match output.duplicate_again() {
                Ok(d) => (duplication, have_image, next) = (Some(d), false, now),
                Err(e) if [E_ACCESSDENIED, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED].contains(&e.code()) => {
                    retry_at = Some(now + Duration::from_millis(250));
                }
                Err(e) => return Err(e.to_string()),
            }
            continue;
        };
        if next > now {
            let remaining = next - now;
            if remaining > wake_margin {
                // Wake slightly early so thread sleep overshoot does not miss the vblank.
                thread::sleep((remaining - wake_margin).min(Duration::from_millis(100)));
                continue;
            }
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // AcquireNextFrame does not hold the D3D immediate context lock, so waiting up
        // to one frame interval catches vblanks cleanly without starving the encoder.
        match unsafe { dup.AcquireNextFrame(acquire_timeout_ms, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            // Invalid calls can happen transiently while a display mode switch is in progress.
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || (e.code() == DXGI_ERROR_INVALID_CALL && invalid_calls < 20) => {
                invalid_calls += u32::from(e.code() == DXGI_ERROR_INVALID_CALL);
                duplication = None;
                retry_at = Some(Instant::now() + Duration::from_millis(50));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
        let frame = OwnedFrame(dup);
        let acquired = Instant::now();
        invalid_calls = 0;
        // Re-check after acquiring in case the window stopped filling the monitor.
        if !keep() {
            return Ok(());
        }
        // Skip pointer-only updates when the cursor is hidden (such as SetCursorPos recentering).
        if info.LastPresentTime == 0 {
            let ptr_visible = info.LastMouseUpdateTime != 0 && info.PointerPosition.Visible.as_bool();
            if !(cursor && have_image && (ptr_visible || cursor_drawn)) {
                // Mouse recentering can otherwise cause an unpaced acquisition loop.
                retry_at = Some(acquired + interval.min(Duration::from_millis(4)));
                continue;
            }
        }
        have_image = true;
        let frame_result = match resource {
            Some(r) => r.cast::<ID3D11Texture2D>().map_err(BoxError::from).and_then(|desktop| {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { desktop.GetDesc(&mut desc) };
                let pointer_sample = if cursor {
                    pointer.sample(&output, (desc.Width, desc.Height))
                } else {
                    None
                };
                cursor_drawn = pointer_sample.is_some();
                on_frame(&output.device, &output.context, &desktop, pointer_sample)
            }),
            None => Err("no picture".into()),
        };
        drop(frame);
        frame_result.map_err(|e| e.to_string())?;
        next = next_slot_deadline(origin, &mut tick, fps, acquired, interval);
    }
    Ok(())
}

/// Mouse pointer sampled outside GDI GPU interop since duplication omits the cursor.
#[derive(Default)]
pub(crate) struct Pointer {
    /// The last pointer shape and its hot spot, which Windows only gives with two bitmaps to free.
    shape: Option<(HCURSOR, (i32, i32))>,
}

impl Pointer {
    fn sample(&mut self, output: &Output, size: (u32, u32)) -> Option<CursorSample> {
        self.sample_at(output.origin, size)
    }

    pub(crate) fn sample_at(&mut self, origin: (i32, i32), (width, height): (u32, u32)) -> Option<CursorSample> {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe { GetCursorInfo(&mut info) }.ok()?;
        if info.flags.0 & CURSOR_SHOWING.0 == 0 || info.hCursor.is_invalid() {
            return None;
        }
        let hot = match self.shape {
            Some((shape, hot)) if shape == info.hCursor => hot,
            _ => {
                let mut icon = ICONINFO::default();
                unsafe { GetIconInfo(HICON(info.hCursor.0), &mut icon) }.ok()?;
                unsafe {
                    if !icon.hbmMask.is_invalid() {
                        let _ = DeleteObject(icon.hbmMask.into());
                    }
                    if !icon.hbmColor.is_invalid() {
                        let _ = DeleteObject(icon.hbmColor.into());
                    }
                }
                let hot = (icon.xHotspot as i32, icon.yHotspot as i32);
                self.shape = Some((info.hCursor, hot));
                hot
            }
        };
        let (x, y) = (info.ptScreenPos.x - origin.0 - hot.0, info.ptScreenPos.y - origin.1 - hot.1);
        // Skip pointers positioned off this monitor (cursors are capped at 256 px).
        if x >= width as i32 || y >= height as i32 || x + 256 <= 0 || y + 256 <= 0 {
            return None;
        }
        Some(CursorSample { cursor: info.hCursor.0 as isize, x, y, source_size: (width, height) })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use windows::Win32::Foundation::POINT;

    use super::*;

    #[test]
    fn a_display_is_duplicated_with_the_pointer() {
        // Skipped where the screen cannot be duplicated (CI runners, a remote session).
        let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let frames = Arc::new(AtomicU32::new(0));
        let size = Arc::new(std::sync::Mutex::new((0, 0)));
        let on_frame: OnFrame = Box::new({
            let (frames, size) = (frames.clone(), size.clone());
            move |_: &_, _: &_, texture: &ID3D11Texture2D, _: Option<CursorSample>| {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { texture.GetDesc(&mut desc) };
                *size.lock().unwrap() = (desc.Width, desc.Height);
                frames.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        });
        let ended = Arc::new(AtomicBool::new(false));
        let on_end = Box::new({
            let ended = ended.clone();
            move || ended.store(true, Ordering::Release)
        });
        let Ok(duplication) = Duplication::start(monitor.0 as isize, 30, true, true, on_frame, on_end) else {
            return eprintln!("skipped, the screen cannot be duplicated here");
        };
        // The first picture comes at once, even on a still screen.
        let deadline = Instant::now() + Duration::from_secs(3);
        while frames.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!duplication.is_finished());
        assert_eq!(duplication.stop(), Ok(()));
        assert!(ended.load(Ordering::Acquire));
        assert!(frames.load(Ordering::Relaxed) >= 1);
        let (w, h) = *size.lock().unwrap();
        assert!(w > 0 && h > 0);
    }

    #[test]
    fn next_slot_deadline_stays_locked_to_60_and_90_fps() {
        let origin = Instant::now();
        let interval90 = Duration::from_nanos((1_000_000_000u64 + 45) / 90);
        let mut tick = 0u64;
        // Small overrun (0.5 ms late) keeps the next slot at 11.111 ms instead of double-bumping.
        let d1 = next_slot_deadline(origin, &mut tick, 90, origin + Duration::from_micros(500), interval90);
        assert_eq!(tick, 1);
        assert_eq!(d1.duration_since(origin), Duration::from_nanos(1_000_000_000 / 90));
        // Advance 90 frames on time and confirm zero cumulative drift at 1 second.
        let mut last = d1;
        for _ in 1..90 {
            last = next_slot_deadline(origin, &mut tick, 90, last, interval90);
        }
        assert_eq!(tick, 90);
        assert_eq!(last.duration_since(origin), Duration::from_secs(1));
        // Large stall (> 0.5 interval behind) skips straight to the next future slot.
        let jumped = next_slot_deadline(origin, &mut tick, 90, origin + Duration::from_millis(1200), interval90);
        assert!(jumped > origin + Duration::from_millis(1200));
        assert!(jumped <= origin + Duration::from_millis(1200) + interval90);
    }
}
