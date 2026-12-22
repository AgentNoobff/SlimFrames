//! Hardware H.264/HEVC/AV1 encoder producing VFR (or optional CFR) MP4 output.
//!
//! When no cursor overlay is needed, `push_frame` converts directly from the capture texture
//! into an NV12 texture ring via `ID3D11VideoProcessor`. Otherwise it copies onto a BGRA canvas,
//! draws the cursor quad, and converts to NV12 for Media Foundation.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LUID, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_MAP_READ, D3D11_MAP_WRITE, D3D11_MAPPED_SUBRESOURCE,
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Query, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource};
use windows::Win32::Media::MediaFoundation::IMFMediaType;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::Interface;

use super::amf::AmfEncoder;
use super::capture::WakeCallback;
use super::cursor::{CursorOverlay, CursorSample, map_cursor_placement};
use super::mf::{Aac, BlitFlip, Converter, Media, Mp4, Scaler, VideoEncoder, VideoEvent, mark_backend_codec_unsupported};
use super::nvenc::NvencEncoder;
use super::qsv::QsvEncoder;
pub use super::mf::{
    CodecSupport, EncoderBackendKind, EncoderProbeReport, current_probe_report,
    probe_encoders_early,
};
use crate::capture::{Placement, placement};
use crate::config::{EncoderBackend, EncoderPreset, Quality, RateControl, VideoCodec};
use crate::media::{self, Clock, Muxer, Packet, Stream, TICKS_PER_SECOND};

/// NV12 texture ring (24 textures, ~74 MB at 1080p or ~33 MB at 720p).
/// QuickSync with `LowLatencyMode = false` can hold ~14 surfaces in-flight, so 24 slots leave
/// headroom for queued, in-flight, and keepalive surfaces.
const FRAME_TEXTURES: usize = 24;
const BRIDGE_SLOTS: usize = 3;
const STOP_WAIT: Duration = Duration::from_secs(10);
const VFR_KEEPALIVE: Duration = Duration::from_millis(300);

pub struct EncoderSettings {
    pub area: (u32, u32),
    pub input: (u32, u32),
    pub output: (u32, u32),
    pub fps: u32,
    pub codec: VideoCodec,
    pub quality: Quality,
    pub gop_seconds: u32,
    pub audio_tracks: usize,
    pub stretch_16_9: bool,
    pub cfr: bool,
    pub game_priority: bool,
    pub qsv_low_power: bool,
    pub backend: EncoderBackend,
    pub preset: EncoderPreset,
}

enum HardwareVideoEncoder {
    Nvenc(NvencEncoder),
    Amf(AmfEncoder),
    Qsv(QsvEncoder),
    Mf(VideoEncoder),
}

impl HardwareVideoEncoder {
    fn backend_kind(&self) -> EncoderBackendKind {
        match self {
            Self::Nvenc(_) => EncoderBackendKind::Nvenc,
            Self::Amf(_) => EncoderBackendKind::Amf,
            Self::Qsv(_) => EncoderBackendKind::Qsv,
            Self::Mf(_) => EncoderBackendKind::Mf,
        }
    }

    fn requires_16_alignment(&self) -> bool {
        matches!(self.backend_kind(), EncoderBackendKind::Qsv)
    }

    fn requires_context_flush(&self) -> bool {
        matches!(self.backend_kind(), EncoderBackendKind::Nvenc | EncoderBackendKind::Amf)
    }

    fn name(&self) -> &str {
        match self {
            Self::Nvenc(n) => &n.name,
            Self::Amf(a) => &a.name,
            Self::Qsv(q) => &q.name,
            Self::Mf(m) => &m.name,
        }
    }

    fn bind_textures(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), String> {
        match self {
            Self::Nvenc(n) => n.bind_textures(textures),
            Self::Amf(a) => a.bind_textures(textures),
            Self::Qsv(q) => q.bind_textures(textures),
            Self::Mf(m) => m.bind_textures(textures).map_err(|e| e.to_string()),
        }
    }

    fn next_event(&mut self) -> Result<VideoEvent, String> {
        match self {
            Self::Nvenc(n) => n.next_event(),
            Self::Amf(a) => a.next_event(),
            Self::Qsv(q) => q.next_event(),
            Self::Mf(m) => m.next_event().map_err(|e| e.to_string()),
        }
    }

    fn try_next_event(&mut self) -> Result<Option<VideoEvent>, String> {
        match self {
            Self::Nvenc(n) => n.try_next_event(),
            Self::Amf(a) => a.try_next_event(),
            Self::Qsv(q) => q.try_next_event(),
            Self::Mf(m) => m.try_next_event().map_err(|e| e.to_string()),
        }
    }

    fn push_slot(&mut self, slot: usize, texture: &ID3D11Texture2D, time: i64, duration: i64) -> Result<(), String> {
        match self {
            Self::Nvenc(n) => n.push(slot, time, duration),
            Self::Amf(a) => a.push(slot, time, duration),
            Self::Qsv(q) => q.push(slot, time, duration),
            Self::Mf(m) => m.push_slot(slot, texture, time, duration).map_err(|e| e.to_string()),
        }
    }

    fn pull(&mut self) -> Result<Option<Packet>, String> {
        match self {
            Self::Nvenc(n) => n.pull(),
            Self::Amf(a) => a.pull(),
            Self::Qsv(q) => q.pull(),
            Self::Mf(m) => m.pull().map_err(|e| e.to_string()),
        }
    }

    fn force_keyframe(&mut self) {
        match self {
            Self::Nvenc(n) => n.force_keyframe(),
            Self::Amf(a) => a.force_keyframe(),
            Self::Qsv(q) => q.force_keyframe(),
            Self::Mf(m) => m.force_keyframe(),
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        match self {
            Self::Nvenc(n) => n.drain(),
            Self::Amf(a) => a.drain(),
            Self::Qsv(q) => q.drain(),
            Self::Mf(m) => m.drain().map_err(|e| e.to_string()),
        }
    }

    fn output_type(&self) -> Result<IMFMediaType, String> {
        match self {
            Self::Nvenc(n) => n.output_type(),
            Self::Amf(a) => a.output_type(),
            Self::Qsv(q) => q.output_type(),
            Self::Mf(m) => m.output_type().map_err(|e| e.to_string()),
        }
    }
}

type SizedScaler = ((u32, u32), Option<Com<Scaler>>);

#[derive(Clone)]
pub struct Com<T>(pub T);
unsafe impl<T> Send for Com<T> {}
unsafe impl<T> Sync for Com<T> {}

// Live recordings get a bounded packet queue so slow disk writes never run
// under the shared audio/video output lock. Replay saves already have a worker.
pub enum FileWriter {
    Live(std::sync::mpsc::SyncSender<(Stream, Packet)>, JoinHandle<Result<(), String>>),
    Replay(Com<Mp4>),
}

pub type Outputs = media::Outputs<FileWriter>;
pub type PendingFile = media::PendingFile<FileWriter>;

impl Muxer for FileWriter {
    type Format = Com<IMFMediaType>;

    fn create(path: &Path, video: &Self::Format, audio: &[Self::Format], start: i64) -> Result<Self, String> {
        let path = path.to_owned();
        let formats = (video.clone(), audio.to_vec());
        let (tx, rx) = std::sync::mpsc::sync_channel::<(Stream, Packet)>(2048);
        let task = thread::Builder::new().name("recording-writer".into()).spawn(move || {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(|e| e.to_string())?;
            let result = (|| {
                let (video, audio) = formats;
                let audio: Vec<_> = audio.into_iter().map(|a| a.0).collect();
                let mp4 = Mp4::create(&path, &video.0, &audio, start)?;
                for (stream, packet) in rx {
                    mp4.write(stream, &packet)?;
                }
                mp4.finish()
            })();
            unsafe { CoUninitialize() };
            result.map_err(|e| e.to_string())
        }).map_err(|e| e.to_string())?;
        Ok(Self::Live(tx, task))
    }

    fn create_replay(path: &Path, video: &Self::Format, audio: &[Self::Format], start: i64) -> Result<Self, String> {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let audio: Vec<IMFMediaType> = audio.iter().map(|a| a.0.clone()).collect();
        Mp4::create_replay(path, &video.0, &audio, start).map(|m| Self::Replay(Com(m))).map_err(|e| e.to_string())
    }

    fn write(&self, stream: Stream, packet: &Packet) -> Result<(), String> {
        match self {
            Self::Live(tx, _) => tx.try_send((stream, packet.clone())).map_err(|e| format!("MP4 queue: {e}")),
            Self::Replay(file) => file.0.write(stream, packet).map_err(|e| e.to_string()),
        }
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Self::Live(tx, task) => {
                drop(tx);
                task.join().map_err(|_| "MP4 writer stopped unexpectedly".to_string())?
            }
            Self::Replay(file) => file.0.finish_replay().map_err(|e| e.to_string()),
        }
    }
}

struct Canvas {
    texture: Com<ID3D11Texture2D>,
    target: Com<ID3D11RenderTargetView>,
    context: Com<ID3D11DeviceContext>,
    converter: Com<Converter>,
    scaler: Option<SizedScaler>,
    blit_flip: Option<Com<BlitFlip>>,
    cursor: Option<Com<CursorOverlay>>,
    failed_direct: Option<((u32, u32), Instant)>,
}

struct SameLuidFallback {
    src_dev_raw: usize,
    size: (u32, u32),
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    pairs: [(Com<ID3D11Texture2D>, Com<ID3D11Texture2D>); BRIDGE_SLOTS],
    next_idx: usize,
}

#[derive(Default)]
struct SameLuidCache {
    shared_handles: Vec<(usize, Com<ID3D11Texture2D>)>,
    fallback: Option<SameLuidFallback>,
}

struct BridgeSlot {
    cap_stage: Com<ID3D11Texture2D>,
    stage_query: Com<ID3D11Query>,
    enc_stage: Com<ID3D11Texture2D>,
    occupied: bool,
    pts: i64,
}

struct CrossGpuBridge {
    src_device: Com<ID3D11Device>,
    src_canvas: Canvas,
    src_nv12: Vec<Com<ID3D11Texture2D>>,
    nv12_size: (u32, u32),
    slots: [BridgeSlot; BRIDGE_SLOTS],
    write_idx: usize,
    read_idx: usize,
    pending: usize,
}

struct GpuPipeline {
    canvas: Canvas,
    same_luid: SameLuidCache,
    cross_gpu: Option<CrossGpuBridge>,
    first_frame_delivered: bool,
}

struct FrameThrottle {
    interval: i64,
    tolerance: i64,
    has_first: bool,
    next_due: i64,
}

impl FrameThrottle {
    fn new(fps: u32) -> Self {
        let interval = TICKS_PER_SECOND / fps.max(1) as i64;
        let tolerance = interval / 3;
        Self { interval, tolerance, has_first: false, next_due: 0 }
    }

    fn accept(&mut self, started: bool, pts: i64) -> bool {
        if !self.has_first {
            self.has_first = true;
            self.next_due = self.interval;
            return true;
        }
        if !started {
            return false;
        }
        if pts + self.tolerance < self.next_due {
            return false;
        }
        // Keep VSync phase alignment across minor jitter, re-anchoring only after a full gap.
        if pts >= self.next_due + self.interval {
            self.next_due = pts + self.interval;
        } else {
            self.next_due += self.interval;
        }
        true
    }
}

struct Inner {
    textures: Vec<Com<ID3D11Texture2D>>,
    clock: Arc<Clock>,
    started: Arc<AtomicBool>,
    encoded: AtomicU64,
    lagged: AtomicU64,
    stop: AtomicBool,
    fps: u64,
    gop_seconds: u32,
    cfr: bool,
    game_priority: bool,
    queue: Mutex<FrameQueue>,
    queued: Condvar,
    output: Arc<Mutex<Outputs>>,
    on_error: Option<WakeCallback>,
}

impl Inner {
    fn enqueue(&self, pts: i64, slot: usize) {
        let mut queue = self.queue.lock().unwrap();
        // Keep the large surface pool for hardware references. Only supersede
        // unsubmitted frames, never a surface owned by a codec or keepalive.
        if self.cfr {
            // Keep only the newest pending frame so CFR encodes fresh pictures
            // on its tick grid without draining the surface ring.
            queue.frames.clear();
        } else if self.game_priority && queue.frames.len() >= 8 {
            queue.frames.pop_front();
            self.lagged.fetch_add(1, Ordering::Relaxed);
        }
        queue.frames.push_back((pts, slot));
        drop(queue);
        self.queued.notify_one();
    }

    fn record_error(&self, error: String) {
        self.output.lock().unwrap().record_error(error);
        if let Some(cb) = &self.on_error {
            cb();
        }
    }
}

pub struct Encoder {
    inner: Arc<Inner>,
    gpu: Mutex<GpuPipeline>,
    throttle: Mutex<FrameThrottle>,
    aac: Mutex<Vec<Com<Aac>>>,
    thread: Option<JoinHandle<()>>,
    area: (u32, u32),
    input: (u32, u32),
    output: (u32, u32),
    nv12_size: (u32, u32),
    device: Com<ID3D11Device>,
    encode_luid: LUID,
    adapter_name: String,
    route_mode: AtomicU8,
    align_16: bool,
    stretch_16_9: bool,
    encoder_name: String,
    active_backend: EncoderBackendKind,
    active_codec: VideoCodec,
    flush_after_convert: bool,
    fallback_notice: Option<String>,
    _media: Media,
}

impl Encoder {
    pub fn new(
        device: &ID3D11Device,
        s: EncoderSettings,
        clock: Arc<Clock>,
        started: Arc<AtomicBool>,
        outputs: Arc<Mutex<Outputs>>,
        on_error: Option<WakeCallback>,
    ) -> Result<Self, String> {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        super::sys::boost_gpu_device(device, s.game_priority);
        let media = Media::start().map_err(|e| e.to_string())?;
        Self::create(device, s, clock, started, outputs, on_error, media)
    }

    fn create(
        device: &ID3D11Device,
        s: EncoderSettings,
        clock: Arc<Clock>,
        started: Arc<AtomicBool>,
        outputs: Arc<Mutex<Outputs>>,
        on_error: Option<WakeCallback>,
        media: Media,
    ) -> Result<Self, String> {
        let fps = s.fps.max(1);
        let rc = s.quality.rate_control(s.codec, s.output.0, s.output.1, fps);
        let adapter_desc = unsafe {
            device
                .cast::<IDXGIDevice>()
                .ok()
                .and_then(|d| d.GetAdapter().ok())
                .and_then(|a| a.GetDesc().ok())
        };
        let luid = adapter_desc.map(|d| d.AdapterLuid);
        let vendor_id = adapter_desc.map(|d| d.VendorId);
        let adapter_name = adapter_desc
            .map(|d| {
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                String::from_utf16_lossy(&d.Description[..end])
            })
            .unwrap_or_else(|| String::from("Unknown GPU"));
        let (mut video, active_codec, fallback_notice) =
            open_with_fallback(device, luid, vendor_id, s.backend, s.qsv_low_power, s.codec, s.output, fps, s.quality, s.gop_seconds, s.preset, rc)?;
        let encoder_name = video.name().to_owned();
        let active_backend = video.backend_kind();
        let flush_after_convert = video.requires_context_flush();
        let mut aac_encoders = Vec::with_capacity(s.audio_tracks);
        let mut audio_formats = Vec::with_capacity(s.audio_tracks);
        for _ in 0..s.audio_tracks {
            let aac = Aac::new().map_err(|e| e.to_string())?;
            audio_formats.push(Com(aac.output_type().map_err(|e| e.to_string())?));
            aac_encoders.push(Com(aac));
        }
        outputs.lock().unwrap().set_audio_formats(audio_formats);
        let align_16 = video.requires_16_alignment();
        let canvas = create_canvas_with_slots(device, s.input, s.output, FRAME_TEXTURES, align_16)
            .map_err(|e| e.to_string())?;
        let raw_textures = canvas.converter.0.textures();
        let mut nv12_desc = D3D11_TEXTURE2D_DESC::default();
        if let Some(first) = raw_textures.first() {
            unsafe { first.GetDesc(&mut nv12_desc) };
        }
        let nv12_size = (nv12_desc.Width.max(s.output.0), nv12_desc.Height.max(s.output.1));
        video.bind_textures(&raw_textures)?;
        let textures = raw_textures.into_iter().map(Com).collect();
        let inner = Arc::new(Inner {
            textures,
            clock,
            started,
            encoded: AtomicU64::new(0),
            lagged: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            fps: fps as u64,
            gop_seconds: s.gop_seconds,
            cfr: s.cfr,
            game_priority: s.game_priority,
            queue: Mutex::new(FrameQueue::default()),
            queued: Condvar::new(),
            output: outputs,
            on_error,
        });

        let video = Com(video);
        let thread = thread::Builder::new()
            .name("video-encoder".into())
            .spawn({
                let inner = inner.clone();
                move || encode_video(&inner, video)
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            inner,
            gpu: Mutex::new(GpuPipeline {
                canvas,
                same_luid: SameLuidCache::default(),
                cross_gpu: None,
                first_frame_delivered: false,
            }),
            throttle: Mutex::new(FrameThrottle::new(fps)),
            aac: Mutex::new(aac_encoders),
            thread: Some(thread),
            area: s.area,
            input: s.input,
            output: s.output,
            nv12_size,
            device: Com(device.clone()),
            encode_luid: luid.unwrap_or_default(),
            adapter_name,
            route_mode: AtomicU8::new(0),
            align_16,
            stretch_16_9: s.stretch_16_9,
            encoder_name,
            active_backend,
            active_codec,
            flush_after_convert,
            fallback_notice,
            _media: media,
        })
    }

    pub fn push_frame(
        &self,
        source: &ID3D11Texture2D,
        (w, h): (u32, u32),
        region: Option<(u32, u32)>,
        cursor: Option<CursorSample>,
        flip_y: bool,
        done_query: Option<&ID3D11Query>,
        age: Duration,
        paced: bool,
    ) -> bool {
        if self.inner.stop.load(Ordering::Acquire) {
            return false;
        }
        let started = self.inner.started.load(Ordering::Acquire);
        let pts = if started { clock_ticks(self.inner.clock.elapsed().saturating_sub(age)) } else { 0 };
        if !paced && !self.throttle.lock().unwrap().accept(started, pts) {
            return false;
        }
        let placement = placement((w, h), self.input, region);
        let Ok(src_dev) = (unsafe { source.GetDevice() }) else {
            return false;
        };

        let mut gpu = self.gpu.lock().unwrap();
        if src_dev.as_raw() == self.device.0.as_raw() {
            let Some(slot) = self.inner.queue.lock().unwrap().free_slot() else {
                self.inner.lagged.fetch_add(1, Ordering::Relaxed);
                return false;
            };
            if let Err(e) = convert_on_canvas(
                &self.device.0,
                &mut gpu.canvas,
                self.area,
                self.input,
                self.output,
                self.stretch_16_9,
                slot,
                source,
                (w, h),
                &placement,
                cursor,
                flip_y,
            ) {
                self.inner.record_error(format!("the GPU could not convert the picture: {e}"));
                return false;
            }
            unsafe {
                if let Some(q) = done_query {
                    gpu.canvas.context.0.End(q);
                }
                if self.flush_after_convert {
                    gpu.canvas.context.0.Flush();
                }
            }
            gpu.first_frame_delivered = true;
            self.route_mode.store(0, Ordering::Relaxed);
            self.inner.enqueue(pts, slot);
            return true;
        }

        let src_luid = super::duplication::adapter_luid(&src_dev).unwrap_or_default();
        let same_luid = src_luid == self.encode_luid && (src_luid.LowPart != 0 || src_luid.HighPart != 0);
        if same_luid {
            match self.push_same_luid(&mut gpu, &src_dev, source, (w, h), &placement, cursor, flip_y, done_query) {
                Ok(Some(slot)) => {
                    gpu.first_frame_delivered = true;
                    self.route_mode.store(1, Ordering::Relaxed);
                    self.inner.enqueue(pts, slot);
                    return true;
                }
                Ok(None) => return false,
                Err(e) => {
                    self.inner.record_error(format!("the GPU could not share the frame: {e}"));
                    return false;
                }
            }
        }

        self.route_mode.store(2, Ordering::Relaxed);
        match self.push_cross_gpu(&mut gpu, &src_dev, source, (w, h), &placement, cursor, flip_y, done_query, pts) {
            Ok(queued_ok) => queued_ok,
            Err(e) => {
                self.inner.record_error(format!("cross-GPU transfer failed: {e}"));
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_same_luid(
        &self,
        gpu: &mut GpuPipeline,
        src_dev: &ID3D11Device,
        source: &ID3D11Texture2D,
        size: (u32, u32),
        placement: &Placement,
        cursor: Option<CursorSample>,
        flip_y: bool,
        done_query: Option<&ID3D11Query>,
    ) -> windows::core::Result<Option<usize>> {
        let Some(slot) = self.inner.queue.lock().unwrap().free_slot() else {
            self.inner.lagged.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        };
        let src_ctx = unsafe { src_dev.GetImmediateContext()? };
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut src_desc) };

        let opened_shared = if done_query.is_none()
            && (src_desc.MiscFlags & D3D11_RESOURCE_MISC_SHARED.0 as u32) != 0
        {
            let handle = unsafe { source.cast::<IDXGIResource>()?.GetSharedHandle()? };
            let key = handle.0 as usize;
            let tex = if let Some((_, existing)) = gpu.same_luid.shared_handles.iter().find(|(k, _)| *k == key) {
                existing.0.clone()
            } else {
                let mut opened: Option<ID3D11Texture2D> = None;
                unsafe { self.device.0.OpenSharedResource(handle, &raw mut opened)? };
                let opened = opened.expect("OpenSharedResource returned null");
                if gpu.same_luid.shared_handles.len() >= 16 {
                    gpu.same_luid.shared_handles.remove(0);
                }
                gpu.same_luid.shared_handles.push((key, Com(opened.clone())));
                opened
            };
            unsafe { src_ctx.Flush() };
            Some(tex)
        } else {
            None
        };

        if let Some(shared_tex) = opened_shared {
            convert_on_canvas(
                &self.device.0,
                &mut gpu.canvas,
                self.area,
                self.input,
                self.output,
                self.stretch_16_9,
                slot,
                &shared_tex,
                size,
                placement,
                cursor,
                flip_y,
            )?;
            if self.flush_after_convert {
                unsafe { gpu.canvas.context.0.Flush() };
            }
            return Ok(Some(slot));
        }

        let need_rebuild = gpu.same_luid.fallback.as_ref().is_none_or(|f| {
            f.src_dev_raw != src_dev.as_raw() as usize || f.size != size || f.format != src_desc.Format
        });
        if need_rebuild {
            let shared_desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
            };
            let mut pairs = Vec::with_capacity(BRIDGE_SLOTS);
            for _ in 0..BRIDGE_SLOTS {
                let mut src_tex: Option<ID3D11Texture2D> = None;
                unsafe { src_dev.CreateTexture2D(&shared_desc, None, Some(&mut src_tex))? };
                let src_tex = src_tex.expect("CreateTexture2D returned no shared bounce texture");
                let handle = unsafe { src_tex.cast::<IDXGIResource>()?.GetSharedHandle()? };
                let mut enc_tex: Option<ID3D11Texture2D> = None;
                unsafe { self.device.0.OpenSharedResource(handle, &raw mut enc_tex)? };
                pairs.push((
                    Com(src_tex),
                    Com(enc_tex.expect("OpenSharedResource returned null")),
                ));
            }
            let pairs: [(Com<ID3D11Texture2D>, Com<ID3D11Texture2D>); BRIDGE_SLOTS] = pairs
                .try_into()
                .unwrap_or_else(|_| unreachable!("exactly BRIDGE_SLOTS pairs"));
            gpu.same_luid.fallback = Some(SameLuidFallback {
                src_dev_raw: src_dev.as_raw() as usize,
                size,
                format: src_desc.Format,
                pairs,
                next_idx: 0,
            });
        }
        let relay = gpu.same_luid.fallback.as_mut().unwrap();
        let idx = relay.next_idx;
        relay.next_idx = (idx + 1) % BRIDGE_SLOTS;
        let (src_tex, enc_tex) = &relay.pairs[idx];
        unsafe {
            src_ctx.CopyResource(&src_tex.0, source);
            if let Some(q) = done_query {
                src_ctx.End(q);
            }
            src_ctx.Flush();
        }
        convert_on_canvas(
            &self.device.0,
            &mut gpu.canvas,
            self.area,
            self.input,
            self.output,
            self.stretch_16_9,
            slot,
            &enc_tex.0,
            size,
            placement,
            cursor,
            flip_y,
        )?;
        if self.flush_after_convert {
            unsafe { gpu.canvas.context.0.Flush() };
        }
        Ok(Some(slot))
    }

    #[allow(clippy::too_many_arguments)]
    fn push_cross_gpu(
        &self,
        gpu: &mut GpuPipeline,
        src_dev: &ID3D11Device,
        source: &ID3D11Texture2D,
        size: (u32, u32),
        placement: &Placement,
        cursor: Option<CursorSample>,
        flip_y: bool,
        done_query: Option<&ID3D11Query>,
        pts: i64,
    ) -> windows::core::Result<bool> {
        let switched_device = gpu
            .cross_gpu
            .as_ref()
            .is_some_and(|b| b.src_device.0.as_raw() != src_dev.as_raw());
        if switched_device && let Some(mut old_bridge) = gpu.cross_gpu.take() {
            let enc_ctx = &gpu.canvas.context.0;
            self.drain_cross_gpu(&mut old_bridge, enc_ctx, &mut gpu.first_frame_delivered)?;
        }
        if gpu.cross_gpu.is_none() {
            gpu.cross_gpu = Some(CrossGpuBridge::new(
                src_dev,
                &self.device.0,
                self.input,
                self.output,
                self.nv12_size,
                self.align_16,
            )?);
        }

        let enc_ctx = gpu.canvas.context.0.clone();
        let first_delivered = &mut gpu.first_frame_delivered;
        let bridge = gpu.cross_gpu.as_mut().unwrap();

        if bridge.pending == BRIDGE_SLOTS {
            if !self.transfer_oldest_cross_gpu_slot(bridge, &enc_ctx, !self.inner.game_priority, first_delivered)? {
                self.inner.lagged.fetch_add(1, Ordering::Relaxed);
                return Ok(false);
            }
        }

        let w = bridge.write_idx;
        convert_on_canvas(
            src_dev,
            &mut bridge.src_canvas,
            self.area,
            self.input,
            self.output,
            self.stretch_16_9,
            w,
            source,
            size,
            placement,
            cursor,
            flip_y,
        )?;
        unsafe {
            let src_ctx = &bridge.src_canvas.context.0;
            src_ctx.CopyResource(&bridge.slots[w].cap_stage.0, &bridge.src_nv12[w].0);
            src_ctx.End(&bridge.slots[w].stage_query.0);
            if let Some(q) = done_query {
                src_ctx.End(q);
            }
            src_ctx.Flush();
        }
        bridge.slots[w].pts = pts;
        bridge.slots[w].occupied = true;
        bridge.write_idx = (w + 1) % BRIDGE_SLOTS;
        bridge.pending += 1;

        while bridge.pending > 0 {
            // The first frame may be the only one on a static desktop.
            let force_wait = !*first_delivered;
            if !self.transfer_oldest_cross_gpu_slot(bridge, &enc_ctx, force_wait, first_delivered)? {
                break;
            }
        }
        Ok(true)
    }

    fn drain_cross_gpu(
        &self,
        bridge: &mut CrossGpuBridge,
        enc_ctx: &ID3D11DeviceContext,
        first_delivered: &mut bool,
    ) -> windows::core::Result<()> {
        while bridge.pending > 0 {
            if !self.transfer_oldest_cross_gpu_slot(bridge, enc_ctx, true, first_delivered)? {
                break;
            }
        }
        Ok(())
    }

    fn transfer_oldest_cross_gpu_slot(
        &self,
        bridge: &mut CrossGpuBridge,
        enc_ctx: &ID3D11DeviceContext,
        wait: bool,
        first_delivered: &mut bool,
    ) -> windows::core::Result<bool> {
        if bridge.pending == 0 {
            return Ok(false);
        }
        let r = bridge.read_idx;
        let src_ctx = &bridge.src_canvas.context.0;
        let query = &bridge.slots[r].stage_query.0;
        let mut ready = unsafe { super::hook::query_done(src_ctx, query, false) };
        if !ready && !wait {
            return Ok(false);
        }
        if !ready {
            unsafe { src_ctx.Flush() };
            let deadline = Instant::now() + Duration::from_millis(50);
            while Instant::now() < deadline {
                if unsafe { super::hook::query_done(src_ctx, query, false) } {
                    ready = true;
                    break;
                }
                thread::sleep(Duration::from_micros(500));
            }
            if !ready {
                bridge.slots[r].occupied = false;
                bridge.read_idx = (r + 1) % BRIDGE_SLOTS;
                bridge.pending -= 1;
                self.inner.lagged.fetch_add(1, Ordering::Relaxed);
                return Ok(true);
            }
        }

        let Some(enc_slot) = self.inner.queue.lock().unwrap().free_slot() else {
            bridge.slots[r].occupied = false;
            bridge.read_idx = (r + 1) % BRIDGE_SLOTS;
            bridge.pending -= 1;
            self.inner.lagged.fetch_add(1, Ordering::Relaxed);
            return Ok(true);
        };

        let pts = bridge.slots[r].pts;
        copy_nv12_staging_surfaces(
            src_ctx,
            &bridge.slots[r].cap_stage.0,
            enc_ctx,
            &bridge.slots[r].enc_stage.0,
            bridge.nv12_size,
        )?;
        unsafe {
            enc_ctx.CopyResource(&self.inner.textures[enc_slot].0, &bridge.slots[r].enc_stage.0);
            if self.flush_after_convert {
                enc_ctx.Flush();
            }
        }
        bridge.slots[r].occupied = false;
        bridge.read_idx = (r + 1) % BRIDGE_SLOTS;
        bridge.pending -= 1;
        *first_delivered = true;
        self.inner.enqueue(pts, enc_slot);
        Ok(true)
    }

    pub fn name(&self) -> &str {
        &self.encoder_name
    }

    pub fn active_backend(&self) -> EncoderBackendKind {
        self.active_backend
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn route_label(&self) -> &'static str {
        match self.route_mode.load(Ordering::Relaxed) {
            1 => "Same-GPU Shared",
            2 => "Cross-GPU Staging",
            _ => "Direct Zero-Copy",
        }
    }

    pub fn active_codec(&self) -> VideoCodec {
        self.active_codec
    }

    pub fn take_fallback_notice(&mut self) -> Option<String> {
        self.fallback_notice.take()
    }

    pub fn push_audio(&self, track: usize, pcm: &[u8]) {
        let mut guard = self.aac.lock().unwrap();
        let Some(aac) = guard.get_mut(track) else { return };
        match aac.0.encode(pcm) {
            Ok(packets) => self.inner.output.lock().unwrap().audio(track, packets),
            Err(e) => self.inner.record_error(e.to_string()),
        }
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.inner.encoded.load(Ordering::Relaxed), self.inner.lagged.load(Ordering::Relaxed))
    }

    pub fn finish(mut self) -> Option<PendingFile> {
        self.stop_threads();
        self.inner.output.lock().unwrap().take_file()
    }

    fn stop_threads(&mut self) {
        {
            let mut gpu = self.gpu.lock().unwrap();
            let enc_ctx = gpu.canvas.context.0.clone();
            let mut first = gpu.first_frame_delivered;
            if let Some(mut bridge) = gpu.cross_gpu.take() {
                let _ = self.drain_cross_gpu(&mut bridge, &enc_ctx, &mut first);
                gpu.first_frame_delivered = first;
            }
        }
        self.inner.stop.store(true, Ordering::Release);
        self.inner.queued.notify_all();
        if let Some(t) = self.thread.take() {
            let deadline = Instant::now() + STOP_WAIT;
            while !t.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
        let aacs = std::mem::take(&mut *self.aac.lock().unwrap());
        if !aacs.is_empty() {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            for (track, mut aac) in aacs.into_iter().enumerate() {
                if let Ok(packets) = aac.0.drain() {
                    self.inner.output.lock().unwrap().audio(track, packets);
                }
            }
            if com {
                unsafe { CoUninitialize() };
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if self.thread.is_some() || !self.aac.lock().unwrap().is_empty() {
            self.stop_threads();
            if let Some(file) = self.inner.output.lock().unwrap().take_file() {
                let _ = file.finish();
            }
        }
    }
}

fn draw_scaled(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    canvas: &ID3D11Texture2D,
    scaler: &mut Option<SizedScaler>,
    source: &ID3D11Texture2D,
    size: (u32, u32),
    input: (u32, u32),
    placed: RECT,
) -> bool {
    if scaler.as_ref().is_none_or(|(made_for, _)| *made_for != size) {
        let made = Scaler::new(device, canvas, size, input, placed).ok().map(Com);
        *scaler = Some((size, made));
    }
    let Some((_, Some(scaler))) = scaler.as_ref() else { return false };
    scaler.0.draw(ctx, source).is_ok()
}

fn direct_rects(
    (w, h): (u32, u32),
    input: (u32, u32),
    output: (u32, u32),
    placement: &Placement,
    stretch_16_9: bool,
    area: (u32, u32),
) -> Option<(RECT, RECT)> {
    match *placement {
        Placement::Copy => Some((
            RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 },
            RECT { left: 0, top: 0, right: output.0 as i32, bottom: output.1 as i32 },
        )),
        Placement::Crop((ox, oy)) => {
            let (right, bottom) = ((ox + input.0).min(w), (oy + input.1).min(h));
            if right <= ox || bottom <= oy {
                return None;
            }
            let (cw, ch) = (right - ox, bottom - oy);
            let src = RECT { left: ox as i32, top: oy as i32, right: right as i32, bottom: bottom as i32 };
            let dst = if (cw, ch) == input {
                RECT { left: 0, top: 0, right: output.0 as i32, bottom: output.1 as i32 }
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: ((cw as u64 * output.0 as u64) / input.0.max(1) as u64).max(1) as i32,
                    bottom: ((ch as u64 * output.1 as u64) / input.1.max(1) as u64).max(1) as i32,
                }
            };
            Some((src, dst))
        }
        Placement::Scale => Some((
            RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 },
            place((w, h), output, stretch_16_9, area),
        )),
    }
}

fn copy_cropped(
    ctx: &ID3D11DeviceContext,
    dst: &ID3D11Texture2D,
    target: &ID3D11RenderTargetView,
    source: &ID3D11Texture2D,
    (w, h): (u32, u32),
    input: (u32, u32),
    (left, top): (u32, u32),
) {
    let (right, bottom) = ((left + input.0).min(w), (top + input.1).min(h));
    unsafe {
        if (right.saturating_sub(left), bottom.saturating_sub(top)) != input {
            ctx.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0]);
        }
        if right > left && bottom > top {
            let region = D3D11_BOX { left, top, front: 0, right, bottom, back: 1 };
            ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, source, 0, Some(&region));
        }
    }
}

fn place((w, h): (u32, u32), canvas: (u32, u32), stretch: bool, area: (u32, u32)) -> RECT {
    if stretch && (w & !1, h & !1) == area {
        RECT { left: 0, top: 0, right: canvas.0 as i32, bottom: canvas.1 as i32 }
    } else {
        fit((w, h), canvas)
    }
}

fn fit((w, h): (u32, u32), (cw, ch): (u32, u32)) -> RECT {
    let (w, h, cw, ch) = (u64::from(w.max(1)), u64::from(h.max(1)), u64::from(cw), u64::from(ch));
    let (fw, fh) = if w <= cw && h <= ch {
        (w, h)
    } else if cw * h <= ch * w {
        (cw, h * cw / w)
    } else {
        (w * ch / h, ch)
    };
    let (left, top) = ((cw - fw) / 2, (ch - fh) / 2);
    RECT { left: left as i32, top: top as i32, right: (left + fw) as i32, bottom: (top + fh) as i32 }
}

#[allow(clippy::too_many_arguments)]
fn convert_on_canvas(
    device: &ID3D11Device,
    gpu: &mut Canvas,
    area: (u32, u32),
    input: (u32, u32),
    output: (u32, u32),
    stretch_16_9: bool,
    slot: usize,
    source: &ID3D11Texture2D,
    size: (u32, u32),
    placement: &Placement,
    cursor: Option<CursorSample>,
    flip_y: bool,
) -> windows::core::Result<()> {
    let retry_direct = gpu.failed_direct.is_none_or(|(old_size, at)| {
        old_size != size || at.elapsed() > Duration::from_secs(2)
    });
    if cursor.is_none() && retry_direct && (!flip_y || gpu.converter.0.supports_mirror()) {
        if let Some((src_rect, dst_rect)) = direct_rects(size, input, output, placement, stretch_16_9, area) {
            if gpu.converter.0.convert_direct(slot, source, size, src_rect, dst_rect, flip_y).is_ok() {
                gpu.failed_direct = None;
                return Ok(());
            }
            gpu.failed_direct = Some((size, Instant::now()));
        }
    }

    let ctx = &gpu.context.0;
    let mut scaled_rect = None;
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { source.GetDesc(&mut src_desc) };
    let format_mismatch = src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM;
    let use_shader_flip = format_mismatch || (flip_y && (cursor.is_some() || !gpu.converter.0.supports_mirror()));
    let mut flipped_on_canvas = false;
    unsafe {
        if use_shader_flip && matches!(placement, Placement::Copy | Placement::Scale) {
            let rect = match placement {
                Placement::Copy => RECT { left: 0, top: 0, right: input.0 as i32, bottom: input.1 as i32 },
                Placement::Scale => {
                    let r = place(size, input, stretch_16_9, area);
                    scaled_rect = Some(r);
                    r
                }
                Placement::Crop(_) => unreachable!(),
            };
            if gpu.blit_flip.is_none() {
                gpu.blit_flip = BlitFlip::new(device).ok().map(Com);
            }
            if let Some(blit) = gpu.blit_flip.as_mut()
                && blit.0.draw(ctx, &gpu.target.0, input, source, rect, flip_y).is_ok()
            {
                flipped_on_canvas = true;
            }
        }
        if flip_y && !flipped_on_canvas && (cursor.is_some() || !gpu.converter.0.supports_mirror()) {
            // Never silently write an upside-down frame when shader setup fails.
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
        }
        if !flipped_on_canvas {
            match *placement {
                Placement::Copy => {
                    ctx.CopyResource(&gpu.texture.0, source);
                }
                Placement::Scale => {
                    let rect = place(size, input, stretch_16_9, area);
                    if draw_scaled(device, ctx, &gpu.texture.0, &mut gpu.scaler, source, size, input, rect) {
                        scaled_rect = Some(rect);
                    } else {
                        copy_cropped(ctx, &gpu.texture.0, &gpu.target.0, source, size, input, (0, 0));
                    }
                }
                Placement::Crop(origin) => {
                    copy_cropped(ctx, &gpu.texture.0, &gpu.target.0, source, size, input, origin);
                }
            }
        }
        if let Some(sample) = cursor {
            let origin = if let Placement::Crop(o) = *placement { Some(o) } else { None };
            let (cx, cy, scale) = map_cursor_placement(sample.x, sample.y, origin, scaled_rect, sample.source_size);
            if gpu.cursor.is_none() {
                gpu.cursor = CursorOverlay::new(device).ok().map(Com);
            }
            if let Some(overlay) = gpu.cursor.as_mut() {
                let _ = overlay.0.draw(ctx, &gpu.target.0, input, sample, cx, cy, scale);
            }
        }
        gpu.converter.0.set_canvas_mirror(flip_y && !flipped_on_canvas);
        gpu.converter.0.convert(slot)?;
    }
    Ok(())
}

impl CrossGpuBridge {
    fn new(
        src_dev: &ID3D11Device,
        enc_dev: &ID3D11Device,
        input: (u32, u32),
        output: (u32, u32),
        nv12_size: (u32, u32),
        align_16: bool,
    ) -> windows::core::Result<Self> {
        let src_canvas = create_canvas_with_slots(src_dev, input, output, BRIDGE_SLOTS, align_16)?;
        let src_nv12: Vec<Com<ID3D11Texture2D>> = src_canvas.converter.0.textures().into_iter().map(Com).collect();
        let cap_desc = D3D11_TEXTURE2D_DESC {
            Width: nv12_size.0,
            Height: nv12_size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let enc_desc = D3D11_TEXTURE2D_DESC {
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..cap_desc
        };
        let q_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut slots_vec = Vec::with_capacity(BRIDGE_SLOTS);
        for _ in 0..BRIDGE_SLOTS {
            let mut cap_tex = None;
            let mut enc_tex = None;
            let mut q = None;
            unsafe {
                src_dev.CreateTexture2D(&cap_desc, None, Some(&mut cap_tex))?;
                src_dev.CreateQuery(&q_desc, Some(&mut q))?;
                enc_dev.CreateTexture2D(&enc_desc, None, Some(&mut enc_tex))?;
            }
            slots_vec.push(BridgeSlot {
                cap_stage: Com(cap_tex.expect("cap staging texture")),
                stage_query: Com(q.expect("stage query")),
                enc_stage: Com(enc_tex.expect("enc staging texture")),
                occupied: false,
                pts: 0,
            });
        }
        let slots: [BridgeSlot; BRIDGE_SLOTS] = slots_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("exactly BRIDGE_SLOTS elements"));
        Ok(Self {
            src_device: Com(src_dev.clone()),
            src_canvas,
            src_nv12,
            nv12_size,
            slots,
            write_idx: 0,
            read_idx: 0,
            pending: 0,
        })
    }
}

fn copy_nv12_staging_surfaces(
    src_ctx: &ID3D11DeviceContext,
    cap_stage: &ID3D11Texture2D,
    enc_ctx: &ID3D11DeviceContext,
    enc_stage: &ID3D11Texture2D,
    (w, h): (u32, u32),
) -> windows::core::Result<()> {
    let mut src_map = D3D11_MAPPED_SUBRESOURCE::default();
    let mut dst_map = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        src_ctx.Map(cap_stage, 0, D3D11_MAP_READ, 0, Some(&mut src_map))?;
        if let Err(e) = enc_ctx.Map(enc_stage, 0, D3D11_MAP_WRITE, 0, Some(&mut dst_map)) {
            src_ctx.Unmap(cap_stage, 0);
            return Err(e);
        }
        let rows = h as usize + (h as usize / 2);
        let row_bytes = w as usize;
        let sp = src_map.RowPitch as usize;
        let dp = dst_map.RowPitch as usize;
        let s_base = src_map.pData as *const u8;
        let d_base = dst_map.pData as *mut u8;
        for row in 0..rows {
            std::ptr::copy_nonoverlapping(s_base.add(row * sp), d_base.add(row * dp), row_bytes);
        }
        enc_ctx.Unmap(enc_stage, 0);
        src_ctx.Unmap(cap_stage, 0);
    }
    Ok(())
}

#[cfg(test)]
fn create_canvas(device: &ID3D11Device, (w, h): (u32, u32), output: (u32, u32), align_16: bool) -> windows::core::Result<Canvas> {
    create_canvas_with_slots(device, (w, h), output, FRAME_TEXTURES, align_16)
}

fn create_canvas_with_slots(
    device: &ID3D11Device,
    (w, h): (u32, u32),
    output: (u32, u32),
    slots: usize,
    align_16: bool,
) -> windows::core::Result<Canvas> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    let mut target = None;
    unsafe {
        let _ = device.GetImmediateContext()?.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.as_ref().expect("CreateTexture2D returned no texture");
        device.CreateRenderTargetView(texture, None, Some(&mut target))?;
    }
    let texture = texture.expect("CreateTexture2D returned no texture");
    let converter = Converter::new(device, &texture, (w, h), output, slots, align_16)?;
    Ok(Canvas {
        texture: Com(texture),
        target: Com(target.expect("CreateRenderTargetView returned no view")),
        context: Com(unsafe { device.GetImmediateContext()? }),
        converter: Com(converter),
        scaler: None,
        blit_flip: None,
        cursor: None,
        failed_direct: None,
    })
}

fn clock_ticks(elapsed: Duration) -> i64 {
    (elapsed.as_nanos() / 100).min(i64::MAX as u128) as i64
}

#[derive(Default)]
struct FrameQueue {
    frames: VecDeque<(i64, usize)>,
    in_flight: VecDeque<usize>,
    last_slot: Option<usize>,
    next: usize,
}

impl FrameQueue {
    fn free_slot(&mut self) -> Option<usize> {
        for _ in 0..FRAME_TEXTURES {
            let slot = self.next;
            self.next = (slot + 1) % FRAME_TEXTURES;
            if !self.frames.iter().any(|&(_, s)| s == slot)
                && !self.in_flight.contains(&slot)
                && self.last_slot != Some(slot)
            {
                return Some(slot);
            }
        }
        None
    }

    fn take(&mut self) -> Option<(i64, usize)> {
        let frame = self.frames.pop_front()?;
        self.last_slot = Some(frame.1);
        Some(frame)
    }

    fn take_latest(&mut self) -> Option<(i64, usize)> {
        let frame = self.frames.pop_back()?;
        self.frames.clear();
        self.last_slot = Some(frame.1);
        Some(frame)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CfrSlot {
    pts: i64,
    duration: i64,
    deadline: Instant,
}

/// Drift-free rational slot grid used when constant frame rate output is enabled.
struct CfrGrid {
    origin: Instant,
    base_pts: i64,
    fps: u64,
    interval: Duration,
    grace: Duration,
    next_index: u64,
}

impl CfrGrid {
    fn new(origin: Instant, base_pts: i64, fps: u64) -> Self {
        let fps = fps.max(1);
        let interval = Duration::from_nanos((1_000_000_000u64 + fps / 2) / fps);
        let grace = Duration::from_millis(2).min(interval / 5);
        Self { origin, base_pts, fps, interval, grace, next_index: 0 }
    }

    fn reanchor(&mut self, origin: Instant, base_pts: i64) {
        self.origin = origin;
        self.base_pts = base_pts;
        self.next_index = 0;
    }

    fn slot_pts(&self, index: u64) -> i64 {
        self.base_pts + (index as u128 * TICKS_PER_SECOND as u128 / self.fps as u128) as i64
    }

    fn slot_deadline(&self, index: u64) -> Instant {
        self.origin + Duration::from_nanos((index as u128 * 1_000_000_000u128 / self.fps as u128) as u64)
    }

    fn peek(&self) -> CfrSlot {
        let pts = self.slot_pts(self.next_index);
        let next_pts = self.slot_pts(self.next_index + 1);
        let duration = (next_pts - pts).max(1);
        let deadline = self.slot_deadline(self.next_index);
        CfrSlot { pts, duration, deadline }
    }

    fn advance(&mut self) -> CfrSlot {
        let slot = self.peek();
        self.next_index += 1;
        slot
    }
}

enum FrameAction {
    Push(i64, i64, usize),
    Stop,
    CheckEvents,
}

fn poll_or_wait_cfr(inner: &Inner, grid: &mut Option<CfrGrid>) -> FrameAction {
    let mut queue = inner.queue.lock().unwrap();
    if grid.is_none() {
        if let Some((_, slot)) = queue.take_latest() {
            let now = Instant::now();
            let base_pts = clock_ticks(inner.clock.elapsed());
            let mut new_grid = CfrGrid::new(now, base_pts, inner.fps);
            let tick = new_grid.advance();
            *grid = Some(new_grid);
            return FrameAction::Push(tick.pts, tick.duration, slot);
        }
        if inner.stop.load(Ordering::Acquire) {
            return FrameAction::Stop;
        }
        let wait = if queue.in_flight.is_empty() {
            Duration::from_millis(20)
        } else {
            Duration::from_millis(2)
        };
        let (mut queue, _) = inner.queued.wait_timeout(queue, wait).unwrap();
        if let Some((_, slot)) = queue.take_latest() {
            let now = Instant::now();
            let base_pts = clock_ticks(inner.clock.elapsed());
            let mut new_grid = CfrGrid::new(now, base_pts, inner.fps);
            let tick = new_grid.advance();
            *grid = Some(new_grid);
            return FrameAction::Push(tick.pts, tick.duration, slot);
        }
        if inner.stop.load(Ordering::Acquire) {
            return FrameAction::Stop;
        }
        return FrameAction::CheckEvents;
    }

    let g = grid.as_mut().unwrap();
    if inner.stop.load(Ordering::Acquire) {
        return FrameAction::Stop;
    }
    let now = Instant::now();
    let mut peek = g.peek();
    // Re-anchor after a long stall instead of emitting a catch-up burst of duplicates.
    if now > peek.deadline + Duration::from_millis(250).max(g.interval * 4) {
        g.reanchor(now, clock_ticks(inner.clock.elapsed()));
        peek = g.peek();
    }

    let emit_ready = now >= peek.deadline && (!queue.frames.is_empty() || now >= peek.deadline + g.grace);
    if emit_ready {
        let frame_slot = queue.take_latest().map(|(_, s)| s).or(queue.last_slot);
        if let Some(slot) = frame_slot {
            let tick = g.advance();
            return FrameAction::Push(tick.pts, tick.duration, slot);
        }
        let _ = g.advance();
        return FrameAction::CheckEvents;
    }

    let wait_until = if now < peek.deadline { peek.deadline } else { peek.deadline + g.grace };
    let wait = if queue.in_flight.is_empty() {
        wait_until.saturating_duration_since(now)
    } else {
        wait_until.saturating_duration_since(now).min(Duration::from_millis(2))
    };
    let (mut queue, _) = inner.queued.wait_timeout(queue, wait).unwrap();
    if inner.stop.load(Ordering::Acquire) {
        return FrameAction::Stop;
    }
    let wake = Instant::now();
    if wake >= peek.deadline && (!queue.frames.is_empty() || wake >= peek.deadline + g.grace) {
        let frame_slot = queue.take_latest().map(|(_, s)| s).or(queue.last_slot);
        if let Some(slot) = frame_slot {
            let tick = g.advance();
            return FrameAction::Push(tick.pts, tick.duration, slot);
        }
    }
    FrameAction::CheckEvents
}

fn poll_or_wait_frame(inner: &Inner, keepalive_deadline: &mut Instant, default_duration: i64) -> FrameAction {
    let mut queue = inner.queue.lock().unwrap();
    if let Some((pts, slot)) = queue.take() {
        return FrameAction::Push(pts, default_duration, slot);
    }
    if inner.stop.load(Ordering::Acquire) {
        return FrameAction::Stop;
    }
    let now = Instant::now();
    if now >= *keepalive_deadline {
        if let Some(slot) = queue.last_slot {
            return FrameAction::Push(clock_ticks(inner.clock.elapsed()), default_duration, slot);
        }
        *keepalive_deadline = now + VFR_KEEPALIVE;
    }
    let wait = if queue.in_flight.is_empty() {
        keepalive_deadline.saturating_duration_since(now)
    } else {
        // Drain HaveOutput events promptly while surfaces are in flight.
        keepalive_deadline.saturating_duration_since(now).min(Duration::from_millis(2))
    };
    let (mut queue, result) = inner.queued.wait_timeout(queue, wait).unwrap();
    if let Some((pts, slot)) = queue.take() {
        return FrameAction::Push(pts, default_duration, slot);
    }
    if inner.stop.load(Ordering::Acquire) {
        return FrameAction::Stop;
    }
    if !queue.in_flight.is_empty() {
        return FrameAction::CheckEvents;
    }
    if result.timed_out() {
        if let Some(slot) = queue.last_slot {
            return FrameAction::Push(clock_ticks(inner.clock.elapsed()), default_duration, slot);
        }
        *keepalive_deadline = Instant::now() + VFR_KEEPALIVE;
    }
    FrameAction::CheckEvents
}

fn encode_video(inner: &Inner, video: Com<HardwareVideoEncoder>) {
    let mut video = video.0;
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _mm = super::sys::boost_capture_thread(inner.game_priority);
    inner.clock.restart();
    inner.started.store(true, Ordering::Release);
    let fps = inner.fps as i64;
    let default_duration = TICKS_PER_SECOND / fps;
    let gop_ticks = inner.gop_seconds as i64 * TICKS_PER_SECOND;
    let mut last_pushed_pts: Option<i64> = None;
    let mut last_keyframe_push_pts: Option<i64> = None;
    let mut draining = false;
    let mut need_input = false;
    let mut keepalive_deadline = Instant::now() + VFR_KEEPALIVE;
    let mut cfr_grid: Option<CfrGrid> = None;
    loop {
        loop {
            let ev = if !need_input || draining {
                match video.next_event() {
                    Ok(event) => Some(event),
                    Err(e) => {
                        inner.record_error(e);
                        return;
                    }
                }
            } else {
                match video.try_next_event() {
                    Ok(event) => event,
                    Err(e) => {
                        inner.record_error(e);
                        return;
                    }
                }
            };
            let Some(event) = ev else { break };
            match event {
                VideoEvent::NeedInput if !draining => {
                    need_input = true;
                }
                VideoEvent::HaveOutput => match video.pull() {
                    Ok(Some(packet)) => {
                        inner.queue.lock().unwrap().in_flight.pop_front();
                        inner.output.lock().unwrap().video(packet, || video.output_type().map(Com));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        inner.record_error(e);
                        return;
                    }
                },
                VideoEvent::Drained => return,
                _ => {}
            }
        }

        if !need_input || draining {
            continue;
        }

        let action = if inner.cfr {
            poll_or_wait_cfr(inner, &mut cfr_grid)
        } else {
            poll_or_wait_frame(inner, &mut keepalive_deadline, default_duration)
        };
        match action {
            FrameAction::Push(raw_pts, duration, slot) => {
                let pts = raw_pts.max(last_pushed_pts.map_or(0, |p| p + 1));
                let gop_due = last_keyframe_push_pts.is_none_or(|last| pts - last >= gop_ticks);
                let requested = inner.output.lock().unwrap().take_keyframe_request();
                if gop_due || requested {
                    video.force_keyframe();
                    last_keyframe_push_pts = Some(pts);
                }
                let texture = &inner.textures[slot].0;
                if let Err(e) = video.push_slot(slot, texture, pts, duration) {
                    inner.record_error(e);
                    return;
                }
                inner.queue.lock().unwrap().in_flight.push_back(slot);
                last_pushed_pts = Some(pts);
                inner.encoded.fetch_add(1, Ordering::Relaxed);
                need_input = false;
                if !inner.cfr {
                    keepalive_deadline = Instant::now() + VFR_KEEPALIVE;
                }
            }
            FrameAction::Stop => {
                draining = true;
                if video.drain().is_err() {
                    return;
                }
            }
            FrameAction::CheckEvents => {}
        }
    }
}

fn candidate_backends(vendor_id: Option<u32>, backend: EncoderBackend, qsv_low_power: bool) -> Vec<EncoderBackendKind> {
    match backend {
        EncoderBackend::Auto => match vendor_id {
            Some(0x10DE) => vec![EncoderBackendKind::Nvenc, EncoderBackendKind::Mf],
            Some(0x1002) => vec![EncoderBackendKind::Amf, EncoderBackendKind::Mf],
            Some(0x8086) => {
                if qsv_low_power {
                    vec![EncoderBackendKind::Qsv, EncoderBackendKind::Mf]
                } else {
                    vec![EncoderBackendKind::Mf]
                }
            }
            Some(_) => vec![EncoderBackendKind::Mf],
            None => {
                let mut order = Vec::with_capacity(4);
                order.push(EncoderBackendKind::Nvenc);
                order.push(EncoderBackendKind::Amf);
                if qsv_low_power {
                    order.push(EncoderBackendKind::Qsv);
                }
                order.push(EncoderBackendKind::Mf);
                order
            }
        },
        EncoderBackend::Nvenc => vec![EncoderBackendKind::Nvenc, EncoderBackendKind::Mf],
        EncoderBackend::Amf => vec![EncoderBackendKind::Amf, EncoderBackendKind::Mf],
        EncoderBackend::Qsv => vec![EncoderBackendKind::Qsv, EncoderBackendKind::Mf],
        EncoderBackend::Mf => vec![EncoderBackendKind::Mf],
    }
}

fn open_video_backend(
    device: &ID3D11Device,
    kind: EncoderBackendKind,
    codec: VideoCodec,
    output: (u32, u32),
    fps: u32,
    rc: RateControl,
    gop_seconds: u32,
    preset: EncoderPreset,
) -> Result<HardwareVideoEncoder, String> {
    match kind {
        EncoderBackendKind::Nvenc => {
            NvencEncoder::open(device, codec, output, fps, rc, gop_seconds, preset).map(HardwareVideoEncoder::Nvenc)
        }
        EncoderBackendKind::Amf => {
            AmfEncoder::open(device, codec, output, fps, rc, gop_seconds, preset).map(HardwareVideoEncoder::Amf)
        }
        EncoderBackendKind::Qsv => {
            QsvEncoder::open(device, codec, output, fps, rc, gop_seconds, preset).map(HardwareVideoEncoder::Qsv)
        }
        EncoderBackendKind::Mf => {
            VideoEncoder::new(device, codec, output, fps, rc, gop_seconds, preset).map(HardwareVideoEncoder::Mf)
        }
    }
}

fn try_backend_candidates(
    device: &ID3D11Device,
    luid: Option<LUID>,
    candidates: &[EncoderBackendKind],
    codec: VideoCodec,
    output: (u32, u32),
    fps: u32,
    rc: RateControl,
    gop_seconds: u32,
    preset: EncoderPreset,
) -> Result<(HardwareVideoEncoder, bool), String> {
    let mut last_err = format!("no {} encoder available", codec.label());
    for (idx, &kind) in candidates.iter().enumerate() {
        match open_video_backend(device, kind, codec, output, fps, rc, gop_seconds, preset) {
            Ok(enc) => return Ok((enc, idx > 0)),
            Err(e) => {
                if let Some(id) = luid {
                    mark_backend_codec_unsupported(id, kind, codec);
                }
                last_err = e;
            }
        }
    }
    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
fn open_with_fallback(
    device: &ID3D11Device,
    luid: Option<LUID>,
    vendor_id: Option<u32>,
    backend: EncoderBackend,
    qsv_low_power: bool,
    codec: VideoCodec,
    output: (u32, u32),
    fps: u32,
    quality: Quality,
    gop_seconds: u32,
    preset: EncoderPreset,
    rc: RateControl,
) -> Result<(HardwareVideoEncoder, VideoCodec, Option<String>), String> {
    let candidates = candidate_backends(vendor_id, backend, qsv_low_power);
    match try_backend_candidates(device, luid, &candidates, codec, output, fps, rc, gop_seconds, preset) {
        Ok((enc, used_fallback_backend)) => {
            let notice = (backend != EncoderBackend::Auto && used_fallback_backend)
                .then(|| format!("{} unavailable, fell back to {}", candidates[0].label(), enc.backend_kind().label()));
            Ok((enc, codec, notice))
        }
        Err(e) if codec != VideoCodec::H264 => {
            let fallback_rc = quality.rate_control(VideoCodec::H264, output.0, output.1, fps);
            let (enc, _) = try_backend_candidates(device, luid, &candidates, VideoCodec::H264, output, fps, fallback_rc, gop_seconds, preset)
                .map_err(|h| format!("could not start {} ({e}) or fallback H.264 encoder ({h})", codec.label()))?;
            Ok((enc, VideoCodec::H264, Some(format!("{} unavailable, fell back to H.264", codec.label()))))
        }
        Err(e) => Err(format!("could not start the {} encoder ({e})", codec.label())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(r: RECT) -> (i32, i32, i32, i32) {
        (r.left, r.top, r.right, r.bottom)
    }

    #[test]
    fn the_canvas_turns_on_the_device_lock_itself() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
        unsafe {
            let mut device = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None).is_err() {
                return eprintln!("skipped, no GPU");
            }
            let device = device.unwrap();
            let lock = device.GetImmediateContext().unwrap().cast::<ID3D11Multithread>().unwrap();
            assert!(!lock.GetMultithreadProtected().as_bool());
            if let Err(e) = create_canvas(&device, (320, 180), (320, 180), false) {
                return eprintln!("skipped, no GPU video processor: {e}");
            }
            assert!(lock.GetMultithreadProtected().as_bool());
            create_canvas(&device, (320, 180), (320, 180), true)
                .expect("16-aligned canvas must build when unaligned succeeded");
            BlitFlip::new(&device).expect("compiled blit shaders must load on D3D11");
        }
    }

    #[test]
    fn a_slot_is_never_reused_while_queued_or_in_flight_or_last_slot() {
        let mut queue = FrameQueue::default();
        for n in 0..2000i64 {
            if let Some(slot) = queue.free_slot() {
                assert!(!queue.frames.iter().any(|&(_, s)| s == slot));
                assert!(!queue.in_flight.contains(&slot));
                assert_ne!(queue.last_slot, Some(slot));
                queue.frames.push_back((n, slot));
            }
            if n % 3 == 0 && let Some((_, s)) = queue.take() {
                queue.in_flight.push_back(s);
            }
            if n % 4 == 0 {
                queue.in_flight.pop_front();
            }
        }
        // Filling all remaining slots returns None until an in-flight frame is pulled.
        let mut q = FrameQueue::default();
        for i in 0..FRAME_TEXTURES {
            let s = q.free_slot().expect("slot available");
            q.frames.push_back((i as i64, s));
        }
        assert_eq!(q.free_slot(), None);
        let (_, s0) = q.take().unwrap();
        // Still busy as last_slot, including duplicate keepalive entries in in_flight.
        q.in_flight.push_back(s0);
        q.in_flight.push_back(s0);
        assert_eq!(q.free_slot(), None);
        let (_, s1) = q.take().unwrap();
        q.in_flight.push_back(s1);
        // Popping once leaves the duplicate s0 still in_flight, so s0 stays protected.
        assert_eq!(q.in_flight.pop_front(), Some(s0));
        assert_eq!(q.free_slot(), None);
        // Popping the second s0 frees s0 completely.
        assert_eq!(q.in_flight.pop_front(), Some(s0));
        assert_eq!(q.free_slot(), Some(s0));
        // take_latest returns the newest frame, clears older entries, and updates last_slot.
        let mut latest_q = FrameQueue::default();
        latest_q.frames.push_back((10, 1));
        latest_q.frames.push_back((20, 2));
        latest_q.frames.push_back((30, 3));
        assert_eq!(latest_q.take_latest(), Some((30, 3)));
        assert!(latest_q.frames.is_empty());
        assert_eq!(latest_q.last_slot, Some(3));
    }

    #[test]
    fn frame_throttle_caps_bursts_while_allowing_minor_jitter() {
        let mut gate = FrameThrottle::new(60);
        // Initial frame before started=true is accepted once and duplicates are skipped.
        assert!(gate.accept(false, 0));
        assert!(!gate.accept(false, 0));
        // Cap a 240 Hz burst to ~60 fps once started.
        let mut accepted = 0;
        for i in 1..=240 {
            let pts = i * TICKS_PER_SECOND / 240;
            if gate.accept(true, pts) {
                accepted += 1;
            }
        }
        assert!(accepted <= 60, "expected <= 60 frames in 1s, got {accepted}");
        assert!(accepted >= 58, "expected ~60 frames in 1s, got {accepted}");
        // Slight jitter (e.g. 18.7 ms late then back to 33.3 ms VSync) must not drop the next frame.
        let mut jitter = FrameThrottle::new(60);
        assert!(jitter.accept(true, 0));
        assert!(jitter.accept(true, 187_000));
        assert!(jitter.accept(true, 333_333));
        // 90 fps target must accept ~90 frames from a 240 Hz stream.
        let mut gate90 = FrameThrottle::new(90);
        assert!(gate90.accept(true, 0));
        let mut accepted90 = 0;
        for i in 1..=240 {
            let pts = i * TICKS_PER_SECOND / 240;
            if gate90.accept(true, pts) {
                accepted90 += 1;
            }
        }
        assert!((88..=90).contains(&accepted90), "expected ~90 frames in 1s, got {accepted90}");
    }

    #[test]
    fn cfr_grid_produces_exact_60_and_90_fps_without_drift_or_bursts() {
        let origin = Instant::now();
        for fps in [60u64, 90, 120] {
            let mut grid = CfrGrid::new(origin, 0, fps);
            let mut total = 0i64;
            let expected_min = TICKS_PER_SECOND / fps as i64;
            let expected_max = expected_min + 1;
            for i in 0..fps {
                let slot = grid.advance();
                assert!(
                    (expected_min..=expected_max).contains(&slot.duration),
                    "fps={fps} frame={i} bad duration {}",
                    slot.duration
                );
                assert_eq!(slot.pts, total);
                total += slot.duration;
            }
            assert_eq!(total, TICKS_PER_SECOND, "fps={fps} drifted over 1s");
            assert_eq!(grid.peek().pts, TICKS_PER_SECOND);
        }
    }

    #[test]
    fn direct_rects_handle_copy_crop_and_scale() {
        let full = direct_rects((1920, 1080), (1920, 1080), (1280, 720), &Placement::Copy, false, (1920, 1080)).unwrap();
        assert_eq!((rect(full.0), rect(full.1)), ((0, 0, 1920, 1080), (0, 0, 1280, 720)));
        let crop = direct_rects((1920, 1080), (960, 540), (960, 540), &Placement::Crop((480, 270)), false, (960, 540)).unwrap();
        assert_eq!((rect(crop.0), rect(crop.1)), ((480, 270, 1440, 810), (0, 0, 960, 540)));
        let stretch = direct_rects((1350, 1080), (1920, 1080), (1280, 720), &Placement::Scale, true, (1350, 1080)).unwrap();
        assert_eq!((rect(stretch.0), rect(stretch.1)), ((0, 0, 1350, 1080), (0, 0, 1280, 720)));
        let empty = direct_rects((400, 200), (960, 540), (960, 540), &Placement::Crop((480, 270)), false, (960, 540));
        assert!(empty.is_none());
    }

    #[test]
    fn a_resized_window_is_scaled_down_to_fit_and_centred() {
        let canvas = (1280, 720);
        assert_eq!(rect(fit((1280, 720), canvas)), (0, 0, 1280, 720));
        assert_eq!(rect(fit((2560, 1440), canvas)), (0, 0, 1280, 720));
        assert_eq!(rect(fit((2560, 720), canvas)), (0, 180, 1280, 540));
        assert_eq!(rect(fit((1280, 1440), canvas)), (320, 0, 960, 720));
        assert_eq!(rect(fit((640, 360), canvas)), (320, 180, 960, 540));
        assert_eq!(rect(fit((1600, 500), canvas)), (0, 160, 1280, 560));
    }

    #[test]
    fn stretch_to_screen_fills_the_whole_canvas() {
        let canvas = (1920, 1080);
        let area = (1350, 1080);
        assert_eq!(rect(place((1350, 1080), canvas, true, area)), (0, 0, 1920, 1080));
        assert_eq!(rect(place((1351, 1081), canvas, true, area)), (0, 0, 1920, 1080));
        assert_eq!(rect(place((2560, 1440), canvas, true, (2560, 1440))), (0, 0, 1920, 1080));
        assert_eq!(rect(place((1350, 1080), canvas, false, area)), (285, 0, 1635, 1080));
        assert_eq!(rect(place((640, 360), canvas, false, (640, 360))), (640, 360, 1280, 720));
        assert_eq!(rect(place((1440, 2560), (3840, 2160), true, (1440, 2560))), (0, 0, 3840, 2160));
        assert_eq!(rect(place((1600, 1080), canvas, true, area)), (160, 0, 1760, 1080));
        assert_eq!(rect(place((1000, 1080), canvas, true, area)), (460, 0, 1460, 1080));
    }

    #[test]
    fn candidate_backends_honor_explicit_and_auto_preferences() {
        assert_eq!(
            candidate_backends(Some(0x10DE), EncoderBackend::Auto, true),
            vec![EncoderBackendKind::Nvenc, EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(Some(0x1002), EncoderBackend::Auto, true),
            vec![EncoderBackendKind::Amf, EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(Some(0x8086), EncoderBackend::Auto, true),
            vec![EncoderBackendKind::Qsv, EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(Some(0x8086), EncoderBackend::Auto, false),
            vec![EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(None, EncoderBackend::Auto, true),
            vec![EncoderBackendKind::Nvenc, EncoderBackendKind::Amf, EncoderBackendKind::Qsv, EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(Some(0x8086), EncoderBackend::Nvenc, false),
            vec![EncoderBackendKind::Nvenc, EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(Some(0x10DE), EncoderBackend::Amf, false),
            vec![EncoderBackendKind::Amf, EncoderBackendKind::Mf]
        );
        assert_eq!(
            candidate_backends(Some(0x10DE), EncoderBackend::Qsv, false),
            vec![EncoderBackendKind::Qsv, EncoderBackendKind::Mf]
        );
        assert_eq!(candidate_backends(Some(0x10DE), EncoderBackend::Mf, true), vec![EncoderBackendKind::Mf]);
    }

    #[test]
    fn cross_gpu_bridge_transfers_nv12_between_two_devices() {
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
        };
        unsafe {
            let create = |kind| {
                let mut dev = None;
                let _ = D3D11CreateDevice(
                    None,
                    kind,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    None,
                );
                dev
            };
            let Some(hw) = create(D3D_DRIVER_TYPE_HARDWARE) else {
                return eprintln!("skipped, no hardware D3D11 device");
            };
            let Some(warp) = create(D3D_DRIVER_TYPE_WARP) else {
                return eprintln!("skipped, no WARP D3D11 device");
            };
            let Ok(mut bridge) = CrossGpuBridge::new(&hw, &warp, (64, 64), (64, 64), (64, 64), false) else {
                return eprintln!("skipped, VideoProcessor unavailable on WARP");
            };
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 64,
                Height: 64,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let pixel = [0x80u8, 0x40, 0xC0, 0xFF];
            let init_data = vec![pixel; 64 * 64];
            let sub = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
                pSysMem: init_data.as_ptr().cast(),
                SysMemPitch: 64 * 4,
                SysMemSlicePitch: 0,
            };
            let mut src_tex = None;
            hw.CreateTexture2D(&desc, Some(&sub), Some(&mut src_tex)).unwrap();
            let src_tex = src_tex.unwrap();
            convert_on_canvas(
                &hw,
                &mut bridge.src_canvas,
                (64, 64),
                (64, 64),
                (64, 64),
                false,
                0,
                &src_tex,
                (64, 64),
                &Placement::Copy,
                None,
                false,
            )
            .unwrap();
            let hw_ctx = bridge.src_canvas.context.0.clone();
            let warp_ctx = warp.GetImmediateContext().unwrap();
            hw_ctx.CopyResource(&bridge.slots[0].cap_stage.0, &bridge.src_nv12[0].0);
            hw_ctx.End(&bridge.slots[0].stage_query.0);
            hw_ctx.Flush();
            while !crate::win::hook::query_done(&hw_ctx, &bridge.slots[0].stage_query.0, false) {
                thread::yield_now();
            }
            copy_nv12_staging_surfaces(&hw_ctx, &bridge.slots[0].cap_stage.0, &warp_ctx, &bridge.slots[0].enc_stage.0, (64, 64)).unwrap();
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            hw_ctx.Map(&bridge.slots[0].cap_stage.0, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let sample_y = *(map.pData as *const u8);
            hw_ctx.Unmap(&bridge.slots[0].cap_stage.0, 0);
            assert!(sample_y > 0, "expected converted luma to be non-zero");
        }
    }
}
