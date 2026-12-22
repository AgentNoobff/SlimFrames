//! Direct AMD AMF hardware encoder backed by `amfrt64.dll`.
//! Falls back to Media Foundation whenever AMD hardware or AMF runtime is unavailable.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::IMFMediaType;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Interface, PCSTR, s, w};

use super::mf::{
    CodecSupport, VideoEvent, build_av1_codec_config_from_obu, build_encoded_video_type,
    default_mpeg2_profile,
};
use crate::config::{EncoderPreset, RateControl, VideoCodec};
use crate::media::Packet;

const AMD_VENDOR_ID: u32 = 0x1002;
const ASYNC_DEPTH: usize = 6;

const AMF_OK: i32 = 0;
const AMF_EOF: i32 = 23;
const AMF_REPEAT: i32 = 24;
const AMF_INPUT_FULL: i32 = 25;
const AMF_NEED_MORE_INPUT: i32 = 44;

const AMF_SURFACE_NV12: i32 = 1;
const AMF_DX11_0: i32 = 110;
const AMF_DATA_BUFFER: i32 = 0;

const AMF_VARIANT_EMPTY: i32 = 0;
const AMF_VARIANT_BOOL: i32 = 1;
const AMF_VARIANT_INT64: i32 = 2;
const AMF_VARIANT_SIZE: i32 = 5;
const AMF_VARIANT_RATE: i32 = 7;
const AMF_VARIANT_INTERFACE: i32 = 12;

const AMF_VIDEO_CONVERTER_COLOR_PROFILE_709: i64 = 1;

const IID_AMF_BUFFER: AmfGuid = AmfGuid {
    data1: 0xb04b_7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data4: [0xb6, 0x91, 0xba, 0xa4, 0x74, 0x0f, 0x9f, 0xcb],
};

#[repr(C)]
#[derive(Clone, Copy)]
struct AmfGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AmfSize {
    width: i32,
    height: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AmfRate {
    num: u32,
    den: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union AmfVariantUnion {
    bool_value: u8,
    int64_value: i64,
    size_value: AmfSize,
    rate_value: AmfRate,
    p_interface: *mut c_void,
    raw: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AmfVariantStruct {
    ty: i32,
    _pad: u32,
    val: AmfVariantUnion,
}

impl Default for AmfVariantStruct {
    fn default() -> Self {
        Self {
            ty: AMF_VARIANT_EMPTY,
            _pad: 0,
            val: AmfVariantUnion { raw: [0; 16] },
        }
    }
}

impl AmfVariantStruct {
    fn from_bool(v: bool) -> Self {
        let mut out = Self { ty: AMF_VARIANT_BOOL, ..Default::default() };
        out.val.bool_value = u8::from(v);
        out
    }

    fn from_i64(v: i64) -> Self {
        let mut out = Self { ty: AMF_VARIANT_INT64, ..Default::default() };
        out.val.int64_value = v;
        out
    }

    fn from_size(width: u32, height: u32) -> Self {
        let mut out = Self { ty: AMF_VARIANT_SIZE, ..Default::default() };
        out.val.size_value = AmfSize { width: width as i32, height: height as i32 };
        out
    }

    fn from_rate(num: u32, den: u32) -> Self {
        let mut out = Self { ty: AMF_VARIANT_RATE, ..Default::default() };
        out.val.rate_value = AmfRate { num, den };
        out
    }

    fn as_i64(&self) -> Option<i64> {
        (self.ty == AMF_VARIANT_INT64).then(|| unsafe { self.val.int64_value })
    }

    fn as_interface(&self) -> Option<*mut c_void> {
        (self.ty == AMF_VARIANT_INTERFACE)
            .then(|| unsafe { self.val.p_interface })
            .filter(|p| !p.is_null())
    }
}

#[repr(C)]
struct AmfInterfaceVtbl {
    acquire: unsafe extern "system" fn(*mut c_void) -> i32,
    release: unsafe extern "system" fn(*mut c_void) -> i32,
    query_interface: unsafe extern "system" fn(*mut c_void, *const AmfGuid, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct AmfInterface {
    vtbl: *const AmfInterfaceVtbl,
}

#[repr(C)]
struct AmfFactoryVtbl {
    create_context: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    create_component: unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, *mut *mut c_void) -> i32,
    _rest: [*const c_void; 5],
}

#[repr(C)]
struct AmfFactory {
    vtbl: *const AmfFactoryVtbl,
}

#[repr(C)]
struct AmfContextVtbl {
    base: AmfInterfaceVtbl,
    set_property: unsafe extern "system" fn(*mut c_void, *const u16, AmfVariantStruct) -> i32,
    get_property: unsafe extern "system" fn(*mut c_void, *const u16, *mut AmfVariantStruct) -> i32,
    _props: [*const c_void; 8],
    terminate: unsafe extern "system" fn(*mut c_void) -> i32,
    _dx9: [*const c_void; 4],
    init_dx11: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> i32,
    _mid: [*const c_void; 30],
    create_surface_from_dx11_native:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void, *mut c_void) -> i32,
}

#[repr(C)]
struct AmfContext {
    vtbl: *const AmfContextVtbl,
}

#[repr(C)]
struct AmfComponentVtbl {
    base: AmfInterfaceVtbl,
    set_property: unsafe extern "system" fn(*mut c_void, *const u16, AmfVariantStruct) -> i32,
    get_property: unsafe extern "system" fn(*mut c_void, *const u16, *mut AmfVariantStruct) -> i32,
    _props: [*const c_void; 12],
    init: unsafe extern "system" fn(*mut c_void, i32, i32, i32) -> i32,
    _reinit: *const c_void,
    terminate: unsafe extern "system" fn(*mut c_void) -> i32,
    drain: unsafe extern "system" fn(*mut c_void) -> i32,
    _flush: *const c_void,
    submit_input: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    query_output: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    _caps_pad: [*const c_void; 2],
    get_caps: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct AmfComponent {
    vtbl: *const AmfComponentVtbl,
}

#[repr(C)]
struct AmfDataVtbl {
    base: AmfInterfaceVtbl,
    set_property: unsafe extern "system" fn(*mut c_void, *const u16, AmfVariantStruct) -> i32,
    get_property: unsafe extern "system" fn(*mut c_void, *const u16, *mut AmfVariantStruct) -> i32,
    _props: [*const c_void; 12],
    get_data_type: unsafe extern "system" fn(*mut c_void) -> i32,
    _is_reusable: *const c_void,
    set_pts: unsafe extern "system" fn(*mut c_void, i64),
    get_pts: unsafe extern "system" fn(*mut c_void) -> i64,
    set_duration: unsafe extern "system" fn(*mut c_void, i64),
    get_duration: unsafe extern "system" fn(*mut c_void) -> i64,
}

#[repr(C)]
struct AmfBufferVtbl {
    data: AmfDataVtbl,
    _set_size: *const c_void,
    get_size: unsafe extern "system" fn(*mut c_void) -> usize,
    get_native: unsafe extern "system" fn(*mut c_void) -> *mut c_void,
}

#[repr(C)]
struct AmfData {
    vtbl: *const AmfDataVtbl,
}

#[repr(C)]
struct AmfBuffer {
    vtbl: *const AmfBufferVtbl,
}

const _: () = {
    assert!(size_of::<AmfGuid>() == 16);
    assert!(size_of::<AmfVariantStruct>() == 24);
    assert!(offset_of!(AmfVariantStruct, ty) == 0);
    assert!(offset_of!(AmfVariantStruct, val) == 8);

    assert!(offset_of!(AmfFactoryVtbl, create_context) == 0);
    assert!(offset_of!(AmfFactoryVtbl, create_component) == 8);

    assert!(offset_of!(AmfContextVtbl, terminate) == 13 * size_of::<*const c_void>());
    assert!(offset_of!(AmfContextVtbl, init_dx11) == 18 * size_of::<*const c_void>());
    assert!(offset_of!(AmfContextVtbl, create_surface_from_dx11_native) == 49 * size_of::<*const c_void>());

    assert!(offset_of!(AmfComponentVtbl, set_property) == 3 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, get_property) == 4 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, init) == 17 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, terminate) == 19 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, drain) == 20 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, submit_input) == 22 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, query_output) == 23 * size_of::<*const c_void>());
    assert!(offset_of!(AmfComponentVtbl, get_caps) == 26 * size_of::<*const c_void>());

    assert!(offset_of!(AmfDataVtbl, set_property) == 3 * size_of::<*const c_void>());
    assert!(offset_of!(AmfDataVtbl, get_property) == 4 * size_of::<*const c_void>());
    assert!(offset_of!(AmfDataVtbl, get_data_type) == 17 * size_of::<*const c_void>());
    assert!(offset_of!(AmfDataVtbl, set_pts) == 19 * size_of::<*const c_void>());
    assert!(offset_of!(AmfDataVtbl, get_pts) == 20 * size_of::<*const c_void>());
    assert!(offset_of!(AmfDataVtbl, set_duration) == 21 * size_of::<*const c_void>());
    assert!(offset_of!(AmfDataVtbl, get_duration) == 22 * size_of::<*const c_void>());

    assert!(offset_of!(AmfBufferVtbl, get_size) == 24 * size_of::<*const c_void>());
    assert!(offset_of!(AmfBufferVtbl, get_native) == 25 * size_of::<*const c_void>());
};

struct AmfPtr(*mut c_void);

impl AmfPtr {
    unsafe fn from_raw(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for AmfPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let iface = &*(self.0 as *const AmfInterface);
                ((*iface.vtbl).release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

type FnAmfQueryVersion = unsafe extern "C" fn(*mut u64) -> i32;
type FnAmfInit = unsafe extern "C" fn(u64, *mut *mut c_void) -> i32;

struct AmfRuntime {
    module: HMODULE,
    factory: *mut c_void,
}

impl Drop for AmfRuntime {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            let _ = unsafe { FreeLibrary(self.module) };
        }
    }
}

impl AmfRuntime {
    fn load() -> Result<Self, String> {
        let module = unsafe { LoadLibraryExW(w!("amfrt64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .or_else(|_| unsafe { LoadLibraryExW(w!("amfrt64.dll"), None, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) })
            .map_err(|e| format!("amfrt64.dll unavailable ({e})"))?;

        let init_res = (|| -> Result<*mut c_void, String> {
            let sym = |name: PCSTR| -> Result<NonNull<c_void>, String> {
                let addr = unsafe { GetProcAddress(module, name) }
                    .ok_or_else(|| "missing AMF entry point in amfrt64.dll".to_owned())?;
                Ok(NonNull::new(addr as *mut c_void).expect("GetProcAddress returned null"))
            };
            let query_ver: FnAmfQueryVersion =
                unsafe { std::mem::transmute(sym(s!("AMFQueryVersion"))?.as_ptr()) };
            let amf_init: FnAmfInit = unsafe { std::mem::transmute(sym(s!("AMFInit"))?.as_ptr()) };

            let mut ver = 0u64;
            let res = unsafe { query_ver(&mut ver) };
            if res != AMF_OK {
                return Err(format!("AMFQueryVersion failed ({res})"));
            }
            let mut factory = ptr::null_mut();
            let res = unsafe { amf_init(ver, &mut factory) };
            if res != AMF_OK || factory.is_null() {
                return Err(format!("AMFInit failed ({res})"));
            }
            Ok(factory)
        })();

        match init_res {
            Ok(factory) => Ok(Self { module, factory }),
            Err(e) => {
                let _ = unsafe { FreeLibrary(module) };
                Err(e)
            }
        }
    }
}

struct ContextTerminateGuard(Option<AmfPtr>);

impl Drop for ContextTerminateGuard {
    fn drop(&mut self) {
        if let Some(ctx) = self.0.take() {
            let ctx_vtbl = unsafe { &*(*(ctx.as_ptr() as *const AmfContext)).vtbl };
            let _ = unsafe { (ctx_vtbl.terminate)(ctx.as_ptr()) };
        }
    }
}

pub struct AmfEncoder {
    component: Option<AmfPtr>,
    ready_outputs: VecDeque<Packet>,
    textures: Vec<ID3D11Texture2D>,
    context: Option<AmfPtr>,
    in_flight_count: usize,
    input_ready_emitted: bool,
    draining: bool,
    drain_sent: bool,
    drain_eof: bool,
    force_keyframe: bool,
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    nominal_bitrate: u32,
    output_media_type: Option<IMFMediaType>,
    pub name: String,
    // Keep the D3D11 device alive until AMF objects are released, and keep
    // amfrt64.dll loaded last so Drop never calls Release into unmapped code.
    _device: ID3D11Device,
    _runtime: AmfRuntime,
}

unsafe impl Send for AmfEncoder {}

impl AmfEncoder {
    pub fn open(
        device: &ID3D11Device,
        codec: VideoCodec,
        size: (u32, u32),
        fps: u32,
        rate_control: RateControl,
        gop_seconds: u32,
        preset: EncoderPreset,
    ) -> Result<Self, String> {
        let desc = unsafe {
            device
                .cast::<IDXGIDevice>()
                .map_err(|e| e.to_string())?
                .GetAdapter()
                .map_err(|e| e.to_string())?
                .GetDesc()
                .map_err(|e| e.to_string())?
        };
        if desc.VendorId != AMD_VENDOR_ID {
            return Err("not an AMD GPU".into());
        }

        let runtime = AmfRuntime::load()?;
        let factory = unsafe { &*(runtime.factory as *const AmfFactory) };

        let mut ctx_raw = ptr::null_mut();
        let res = unsafe { ((*factory.vtbl).create_context)(runtime.factory, &mut ctx_raw) };
        if res != AMF_OK {
            return Err(format!("AMF CreateContext failed ({res})"));
        }
        let context = unsafe { AmfPtr::from_raw(ctx_raw) }.ok_or("AMF CreateContext returned null")?;

        let ctx_vtbl = unsafe { &*(*(context.as_ptr() as *const AmfContext)).vtbl };
        let res = unsafe { (ctx_vtbl.init_dx11)(context.as_ptr(), device.as_raw(), AMF_DX11_0) };
        if res != AMF_OK {
            return Err(format!("AMFContext::InitDX11 failed ({res})"));
        }

        let mut ctx_guard = ContextTerminateGuard(Some(context));
        let ctx_ptr = ctx_guard.0.as_ref().unwrap().as_ptr();
        let gop_frames = fps.max(1) * gop_seconds.clamp(1, 2);
        let component = open_and_init_component(
            runtime.factory,
            ctx_ptr,
            codec,
            size,
            fps.max(1),
            gop_frames,
            rate_control,
            preset,
        )?;

        let nominal_bitrate = match rate_control {
            RateControl::Vbr { bitrate_bps } => bitrate_bps,
            RateControl::Cqp { nominal_bitrate_bps, .. } => nominal_bitrate_bps,
        };
        let extra = read_extra_data(component.as_ptr(), codec);
        let output_media_type = match (codec, extra) {
            (VideoCodec::AV1, Some(seq)) => {
                let av1c = build_av1_codec_config_from_obu(&seq).unwrap_or_default();
                if av1c.is_empty() {
                    None
                } else {
                    Some(
                        build_encoded_video_type(
                            codec,
                            size,
                            fps,
                            nominal_bitrate,
                            Some(default_mpeg2_profile(codec)),
                            &av1c,
                        )
                        .map_err(|e| e.to_string())?,
                    )
                }
            }
            (VideoCodec::AV1, None) => None,
            (_, seq_opt) => Some(
                build_encoded_video_type(
                    codec,
                    size,
                    fps,
                    nominal_bitrate,
                    Some(default_mpeg2_profile(codec)),
                    seq_opt.as_deref().unwrap_or(&[]),
                )
                .map_err(|e| e.to_string())?,
            ),
        };

        let context = ctx_guard.0.take().expect("context guard active");
        Ok(Self {
            component: Some(component),
            ready_outputs: VecDeque::new(),
            textures: Vec::new(),
            context: Some(context),
            in_flight_count: 0,
            input_ready_emitted: false,
            draining: false,
            drain_sent: false,
            drain_eof: false,
            force_keyframe: false,
            codec,
            size,
            fps,
            nominal_bitrate,
            output_media_type,
            name: format!("AMD AMF ({})", preset.label()),
            _device: device.clone(),
            _runtime: runtime,
        })
    }

    fn component_ptr(&self) -> *mut c_void {
        self.component.as_ref().expect("AMF component active").as_ptr()
    }

    fn context_ptr(&self) -> *mut c_void {
        self.context.as_ref().expect("AMF context active").as_ptr()
    }

    pub fn bind_textures(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), String> {
        if textures.is_empty() {
            return Err("no NV12 textures to bind".into());
        }
        self.textures = textures.to_vec();
        Ok(())
    }

    pub fn next_event(&mut self) -> Result<VideoEvent, String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.poll_outputs()?;
            if !self.ready_outputs.is_empty() {
                return Ok(VideoEvent::HaveOutput);
            }
            if self.draining {
                if !self.drain_sent {
                    self.try_send_drain()?;
                }
                if self.drain_eof {
                    return Ok(VideoEvent::Drained);
                }
                if Instant::now() >= deadline {
                    return Err("AMF drain timed out".into());
                }
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            if self.in_flight_count < ASYNC_DEPTH {
                self.input_ready_emitted = true;
                return Ok(VideoEvent::NeedInput);
            }
            if Instant::now() >= deadline {
                return Err("AMF output timed out".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn try_next_event(&mut self) -> Result<Option<VideoEvent>, String> {
        self.poll_outputs()?;
        if !self.ready_outputs.is_empty() {
            return Ok(Some(VideoEvent::HaveOutput));
        }
        if self.draining && !self.drain_sent {
            self.try_send_drain()?;
        }
        if self.draining && self.drain_eof {
            return Ok(Some(VideoEvent::Drained));
        }
        if !self.draining && !self.input_ready_emitted && self.in_flight_count < ASYNC_DEPTH {
            self.input_ready_emitted = true;
            return Ok(Some(VideoEvent::NeedInput));
        }
        Ok(None)
    }

    pub fn push(&mut self, slot: usize, time: i64, duration: i64) -> Result<(), String> {
        self.input_ready_emitted = false;
        let tex = self.textures.get(slot).ok_or("AMF input texture slot out of range")?;

        // Wrap per submission so CFR/keepalive repeats get isolated PTS/property bags.
        let ctx_ptr = self.context_ptr();
        let ctx_vtbl = unsafe { &*(*(ctx_ptr as *const AmfContext)).vtbl };
        let mut surf_raw = ptr::null_mut();
        let res = unsafe {
            (ctx_vtbl.create_surface_from_dx11_native)(
                ctx_ptr,
                tex.as_raw(),
                &mut surf_raw,
                ptr::null_mut(),
            )
        };
        if res != AMF_OK {
            return Err(format!("AMF CreateSurfaceFromDX11Native failed ({res})"));
        }
        let surface = unsafe { AmfPtr::from_raw(surf_raw) }.ok_or("AMF surface creation returned null")?;

        let data_vtbl = unsafe { &*(*(surface.as_ptr() as *const AmfData)).vtbl };
        unsafe {
            (data_vtbl.set_pts)(surface.as_ptr(), time.max(0));
            (data_vtbl.set_duration)(surface.as_ptr(), duration.max(1));
        }
        if std::mem::take(&mut self.force_keyframe) {
            unsafe {
                match self.codec {
                    VideoCodec::H264 => {
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("ForcePictureType").as_ptr(), AmfVariantStruct::from_i64(2));
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("InsertSPS").as_ptr(), AmfVariantStruct::from_bool(true));
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("InsertPPS").as_ptr(), AmfVariantStruct::from_bool(true));
                    }
                    VideoCodec::HEVC => {
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("HevcForcePictureType").as_ptr(), AmfVariantStruct::from_i64(2));
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("HevcInsertHeader").as_ptr(), AmfVariantStruct::from_bool(true));
                    }
                    VideoCodec::AV1 => {
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("Av1ForceFrameType").as_ptr(), AmfVariantStruct::from_i64(1));
                        let _ = (data_vtbl.set_property)(surface.as_ptr(), w!("Av1ForceInsertSequenceHeader").as_ptr(), AmfVariantStruct::from_bool(true));
                    }
                }
            }
        }

        let comp_ptr = self.component_ptr();
        let comp_vtbl = unsafe { &*(*(comp_ptr as *const AmfComponent)).vtbl };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let res = unsafe { (comp_vtbl.submit_input)(comp_ptr, surface.as_ptr()) };
            match res {
                AMF_OK | AMF_NEED_MORE_INPUT => {
                    self.in_flight_count += 1;
                    return Ok(());
                }
                AMF_INPUT_FULL => {
                    self.poll_outputs()?;
                    if Instant::now() >= deadline {
                        return Err("AMF stayed input-full while submitting".into());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                err => return Err(format!("AMF SubmitInput failed ({err})")),
            }
        }
    }

    pub fn pull(&mut self) -> Result<Option<Packet>, String> {
        self.poll_outputs()?;
        Ok(self.ready_outputs.pop_front())
    }

    pub fn force_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn drain(&mut self) -> Result<(), String> {
        self.draining = true;
        self.try_send_drain()
    }

    pub fn output_type(&self) -> Result<IMFMediaType, String> {
        self.output_media_type
            .clone()
            .ok_or_else(|| "AMF output media type not initialized yet".to_owned())
    }

    fn try_send_drain(&mut self) -> Result<(), String> {
        let comp_ptr = self.component_ptr();
        let comp_vtbl = unsafe { &*(*(comp_ptr as *const AmfComponent)).vtbl };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.drain_sent {
            let res = unsafe { (comp_vtbl.drain)(comp_ptr) };
            match res {
                AMF_OK => self.drain_sent = true,
                AMF_INPUT_FULL => {
                    self.poll_outputs()?;
                    if Instant::now() >= deadline {
                        return Err("AMF Drain timed out while input full".into());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                err => return Err(format!("AMF Drain failed ({err})")),
            }
        }
        Ok(())
    }

    fn poll_outputs(&mut self) -> Result<(), String> {
        let comp_ptr = self.component_ptr();
        let comp_vtbl = unsafe { &*(*(comp_ptr as *const AmfComponent)).vtbl };
        loop {
            let mut out_raw = ptr::null_mut();
            let res = unsafe { (comp_vtbl.query_output)(comp_ptr, &mut out_raw) };
            match res {
                AMF_OK => {
                    let Some(out_ptr) = (unsafe { AmfPtr::from_raw(out_raw) }) else {
                        continue;
                    };
                    self.in_flight_count = self.in_flight_count.saturating_sub(1);
                    if let Some(pkt) = self.extract_packet(&out_ptr)? {
                        self.ready_outputs.push_back(pkt);
                    }
                }
                AMF_REPEAT => return Ok(()),
                AMF_EOF => {
                    self.drain_eof = true;
                    self.in_flight_count = 0;
                    return Ok(());
                }
                err => return Err(format!("AMF QueryOutput failed ({err})")),
            }
        }
    }

    fn extract_packet(&mut self, data: &AmfPtr) -> Result<Option<Packet>, String> {
        let data_vtbl = unsafe { &*(*(data.as_ptr() as *const AmfData)).vtbl };
        let data_type = unsafe { (data_vtbl.get_data_type)(data.as_ptr()) };
        let buf_ptr = if data_type == AMF_DATA_BUFFER {
            None
        } else {
            let mut raw = ptr::null_mut();
            let res = unsafe { (data_vtbl.base.query_interface)(data.as_ptr(), &IID_AMF_BUFFER, &mut raw) };
            if res != AMF_OK {
                return Ok(None);
            }
            unsafe { AmfPtr::from_raw(raw) }
        };
        let buf_raw = buf_ptr.as_ref().map_or(data.as_ptr(), AmfPtr::as_ptr);
        let buf_vtbl = unsafe { &*(*(buf_raw as *const AmfBuffer)).vtbl };
        let size = unsafe { (buf_vtbl.get_size)(buf_raw) };
        let native = unsafe { (buf_vtbl.get_native)(buf_raw) };
        if size == 0 || native.is_null() {
            return Ok(None);
        }

        let bytes: Arc<[u8]> = unsafe { std::slice::from_raw_parts(native.cast::<u8>(), size) }.into();
        let pts = unsafe { (data_vtbl.get_pts)(data.as_ptr()) };
        let duration = unsafe { (data_vtbl.get_duration)(data.as_ptr()) };
        let key = is_keyframe_output(data.as_ptr(), data_vtbl, self.codec);

        if key && self.output_media_type.is_none() && self.codec == VideoCodec::AV1 {
            let av1c = build_av1_codec_config_from_obu(&bytes).unwrap_or_default();
            self.output_media_type = Some(
                build_encoded_video_type(
                    self.codec,
                    self.size,
                    self.fps,
                    self.nominal_bitrate,
                    Some(default_mpeg2_profile(self.codec)),
                    &av1c,
                )
                .map_err(|e| e.to_string())?,
            );
        }

        Ok(Some(Packet { data: bytes, time: pts, duration, key }))
    }
}

impl Drop for AmfEncoder {
    fn drop(&mut self) {
        if let Some(component) = self.component.take() {
            let comp_vtbl = unsafe { &*(*(component.as_ptr() as *const AmfComponent)).vtbl };
            let _ = unsafe { (comp_vtbl.terminate)(component.as_ptr()) };
            drop(component);
        }
        self.ready_outputs.clear();
        self.textures.clear();
        if let Some(context) = self.context.take() {
            let ctx_vtbl = unsafe { &*(*(context.as_ptr() as *const AmfContext)).vtbl };
            let _ = unsafe { (ctx_vtbl.terminate)(context.as_ptr()) };
            drop(context);
        }
    }
}

/// Probes AMD AMF codec support on `device`, returning `None` when not AMD or `amfrt64.dll` absent.
pub fn probe_adapter(device: &ID3D11Device) -> Option<CodecSupport> {
    let desc = unsafe { device.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.GetDesc().ok()? };
    if desc.VendorId != AMD_VENDOR_ID {
        return None;
    }
    let runtime = AmfRuntime::load().ok()?;
    let factory = unsafe { &*(runtime.factory as *const AmfFactory) };
    let mut ctx_raw = ptr::null_mut();
    if unsafe { ((*factory.vtbl).create_context)(runtime.factory, &mut ctx_raw) } != AMF_OK {
        return None;
    }
    let context = unsafe { AmfPtr::from_raw(ctx_raw) }?;
    let ctx_vtbl = unsafe { &*(*(context.as_ptr() as *const AmfContext)).vtbl };
    if unsafe { (ctx_vtbl.init_dx11)(context.as_ptr(), device.as_raw(), AMF_DX11_0) } != AMF_OK {
        return None;
    }

    let ctx_guard = ContextTerminateGuard(Some(context));
    let ctx_ptr = ctx_guard.0.as_ref().unwrap().as_ptr();
    let check_codec = |codec: VideoCodec| -> bool {
        let mut comp_raw = ptr::null_mut();
        if unsafe {
            ((*factory.vtbl).create_component)(
                runtime.factory,
                ctx_ptr,
                component_id_for(codec).as_ptr(),
                &mut comp_raw,
            )
        } != AMF_OK
        {
            return false;
        }
        let Some(comp) = (unsafe { AmfPtr::from_raw(comp_raw) }) else {
            return false;
        };
        let comp_vtbl = unsafe { &*(*(comp.as_ptr() as *const AmfComponent)).vtbl };
        let mut caps_raw = ptr::null_mut();
        let ok = unsafe { (comp_vtbl.get_caps)(comp.as_ptr(), &mut caps_raw) } == AMF_OK && !caps_raw.is_null();
        if let Some(_caps) = unsafe { AmfPtr::from_raw(caps_raw) } {
            let _ = unsafe { (comp_vtbl.terminate)(comp.as_ptr()) };
            return ok;
        }
        let _ = unsafe { (comp_vtbl.terminate)(comp.as_ptr()) };
        ok
    };

    let support = CodecSupport {
        h264: check_codec(VideoCodec::H264),
        hevc: check_codec(VideoCodec::HEVC),
        av1: check_codec(VideoCodec::AV1),
    };
    drop(ctx_guard);
    Some(support)
}

fn component_id_for(codec: VideoCodec) -> windows::core::PCWSTR {
    match codec {
        VideoCodec::H264 => w!("AMFVideoEncoderVCE_AVC"),
        VideoCodec::HEVC => w!("AMFVideoEncoderHW_HEVC"),
        VideoCodec::AV1 => w!("AMFVideoEncoderHW_AV1"),
    }
}

fn set_prop(comp: *mut c_void, name: windows::core::PCWSTR, val: AmfVariantStruct) -> Result<(), String> {
    let vtbl = unsafe { &*(*(comp as *const AmfComponent)).vtbl };
    let res = unsafe { (vtbl.set_property)(comp, name.as_ptr(), val) };
    if res != AMF_OK {
        let prop = unsafe { name.to_string() }.unwrap_or_default();
        return Err(format!("AMF SetProperty({prop}) failed ({res})"));
    }
    Ok(())
}

fn set_prop_opt(comp: *mut c_void, name: windows::core::PCWSTR, val: AmfVariantStruct) {
    let vtbl = unsafe { &*(*(comp as *const AmfComponent)).vtbl };
    let _ = unsafe { (vtbl.set_property)(comp, name.as_ptr(), val) };
}

#[allow(clippy::too_many_arguments)]
fn open_and_init_component(
    factory_ptr: *mut c_void,
    ctx_ptr: *mut c_void,
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    gop_frames: u32,
    rate_control: RateControl,
    preset: EncoderPreset,
) -> Result<AmfPtr, String> {
    let attempts: &[bool] = if preset == EncoderPreset::Fast { &[true, false] } else { &[false] };
    let mut last_err = String::new();
    for &ultra_low_latency in attempts {
        let factory = unsafe { &*(factory_ptr as *const AmfFactory) };
        let component_id = component_id_for(codec);
        let mut comp_raw = ptr::null_mut();
        let res = unsafe {
            ((*factory.vtbl).create_component)(
                factory_ptr,
                ctx_ptr,
                component_id.as_ptr(),
                &mut comp_raw,
            )
        };
        if res != AMF_OK {
            return Err(format!("AMF CreateComponent({}) failed ({res})", codec.label()));
        }
        let component = unsafe { AmfPtr::from_raw(comp_raw) }.ok_or("AMF CreateComponent returned null")?;
        let comp_vtbl = unsafe { &*(*(component.as_ptr() as *const AmfComponent)).vtbl };
        let cfg = configure_component(
            component.as_ptr(),
            codec,
            size,
            fps,
            gop_frames,
            rate_control,
            preset,
            ultra_low_latency,
        );
        if let Err(e) = cfg {
            let _ = unsafe { (comp_vtbl.terminate)(component.as_ptr()) };
            last_err = e;
            continue;
        }
        let res = unsafe { (comp_vtbl.init)(component.as_ptr(), AMF_SURFACE_NV12, size.0 as i32, size.1 as i32) };
        if res == AMF_OK {
            return Ok(component);
        }
        let _ = unsafe { (comp_vtbl.terminate)(component.as_ptr()) };
        last_err = format!("AMFComponent::Init({}) failed ({res})", codec.label());
    }
    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
fn configure_component(
    comp: *mut c_void,
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    gop_frames: u32,
    rc: RateControl,
    preset: EncoderPreset,
    ultra_low_latency: bool,
) -> Result<(), String> {
    match codec {
        VideoCodec::H264 => {
            let usage = if ultra_low_latency { 1 } else { 2 };
            // Usage resets component defaults so it must be configured first.
            set_prop(comp, w!("Usage"), AmfVariantStruct::from_i64(usage))?;
            let qpreset = match preset {
                EncoderPreset::Fast => 1,
                EncoderPreset::Balanced => 0,
                EncoderPreset::Quality => 2,
            };
            set_prop_opt(comp, w!("QualityPreset"), AmfVariantStruct::from_i64(qpreset));
            set_prop_opt(comp, w!("Profile"), AmfVariantStruct::from_i64(100));
            set_prop(comp, w!("FrameSize"), AmfVariantStruct::from_size(size.0, size.1))?;
            set_prop(comp, w!("FrameRate"), AmfVariantStruct::from_rate(fps, 1))?;
            set_prop_opt(comp, w!("IDRPeriod"), AmfVariantStruct::from_i64(i64::from(gop_frames)));
            set_prop_opt(
                comp,
                w!("HeaderInsertionSpacing"),
                AmfVariantStruct::from_i64(i64::from(gop_frames.min(1000))),
            );
            set_prop_opt(comp, w!("BPicturesPattern"), AmfVariantStruct::from_i64(0));
            set_prop_opt(comp, w!("OutColorProfile"), AmfVariantStruct::from_i64(AMF_VIDEO_CONVERTER_COLOR_PROFILE_709));
            set_prop_opt(comp, w!("FullRangeColor"), AmfVariantStruct::from_bool(false));
            match rc {
                RateControl::Vbr { bitrate_bps } => {
                    let peak = bitrate_bps.saturating_mul(3) / 2;
                    set_prop(comp, w!("RateControlMethod"), AmfVariantStruct::from_i64(2))?;
                    set_prop(comp, w!("TargetBitrate"), AmfVariantStruct::from_i64(i64::from(bitrate_bps)))?;
                    set_prop_opt(comp, w!("PeakBitrate"), AmfVariantStruct::from_i64(i64::from(peak)));
                    set_prop_opt(comp, w!("VBVBufferSize"), AmfVariantStruct::from_i64(i64::from(bitrate_bps)));
                    set_prop_opt(comp, w!("EnforceHRD"), AmfVariantStruct::from_bool(true));
                    set_prop_opt(comp, w!("FillData"), AmfVariantStruct::from_bool(false));
                    set_prop_opt(comp, w!("EnableVBAQ"), AmfVariantStruct::from_bool(true));
                }
                RateControl::Cqp { qp, .. } => {
                    let q = i64::from(qp.clamp(1, 51));
                    set_prop_opt(comp, w!("EnableVBAQ"), AmfVariantStruct::from_bool(false));
                    set_prop(comp, w!("RateControlMethod"), AmfVariantStruct::from_i64(0))?;
                    set_prop(comp, w!("QPI"), AmfVariantStruct::from_i64(q))?;
                    set_prop(comp, w!("QPP"), AmfVariantStruct::from_i64(q))?;
                }
            }
        }
        VideoCodec::HEVC => {
            let usage = if ultra_low_latency { 1 } else { 2 };
            set_prop(comp, w!("HevcUsage"), AmfVariantStruct::from_i64(usage))?;
            let qpreset = match preset {
                EncoderPreset::Fast => 10,
                EncoderPreset::Balanced => 5,
                EncoderPreset::Quality => 0,
            };
            set_prop_opt(comp, w!("HevcQualityPreset"), AmfVariantStruct::from_i64(qpreset));
            set_prop_opt(comp, w!("HevcProfile"), AmfVariantStruct::from_i64(1));
            set_prop(comp, w!("HevcFrameSize"), AmfVariantStruct::from_size(size.0, size.1))?;
            set_prop(comp, w!("HevcFrameRate"), AmfVariantStruct::from_rate(fps, 1))?;
            set_prop_opt(comp, w!("HevcGOPSize"), AmfVariantStruct::from_i64(i64::from(gop_frames)));
            set_prop_opt(comp, w!("HevcGOPSPerIDR"), AmfVariantStruct::from_i64(1));
            set_prop_opt(comp, w!("HevcHeaderInsertionMode"), AmfVariantStruct::from_i64(2));
            set_prop_opt(comp, w!("HevcOutColorProfile"), AmfVariantStruct::from_i64(AMF_VIDEO_CONVERTER_COLOR_PROFILE_709));
            set_prop_opt(comp, w!("HevcNominalRange"), AmfVariantStruct::from_i64(0));
            match rc {
                RateControl::Vbr { bitrate_bps } => {
                    let peak = bitrate_bps.saturating_mul(3) / 2;
                    set_prop(comp, w!("HevcRateControlMethod"), AmfVariantStruct::from_i64(2))?;
                    set_prop(comp, w!("HevcTargetBitrate"), AmfVariantStruct::from_i64(i64::from(bitrate_bps)))?;
                    set_prop_opt(comp, w!("HevcPeakBitrate"), AmfVariantStruct::from_i64(i64::from(peak)));
                    set_prop_opt(comp, w!("HevcVBVBufferSize"), AmfVariantStruct::from_i64(i64::from(bitrate_bps)));
                    set_prop_opt(comp, w!("HevcEnforceHRD"), AmfVariantStruct::from_bool(true));
                    set_prop_opt(comp, w!("HevcFillerDataEnable"), AmfVariantStruct::from_bool(false));
                    set_prop_opt(comp, w!("HevcEnableVBAQ"), AmfVariantStruct::from_bool(true));
                }
                RateControl::Cqp { qp, .. } => {
                    let q = i64::from(qp.clamp(1, 51));
                    set_prop_opt(comp, w!("HevcEnableVBAQ"), AmfVariantStruct::from_bool(false));
                    set_prop(comp, w!("HevcRateControlMethod"), AmfVariantStruct::from_i64(0))?;
                    set_prop(comp, w!("HevcQP_I"), AmfVariantStruct::from_i64(q))?;
                    set_prop(comp, w!("HevcQP_P"), AmfVariantStruct::from_i64(q))?;
                }
            }
        }
        VideoCodec::AV1 => {
            // AV1 reverses ultra-low-latency (2) and low-latency (1) relative to H.264/HEVC.
            let usage = if ultra_low_latency { 2 } else { 1 };
            set_prop(comp, w!("Av1Usage"), AmfVariantStruct::from_i64(usage))?;
            let qpreset = match preset {
                EncoderPreset::Fast => 100,
                EncoderPreset::Balanced => 70,
                EncoderPreset::Quality => 30,
            };
            set_prop_opt(comp, w!("Av1QualityPreset"), AmfVariantStruct::from_i64(qpreset));
            set_prop_opt(comp, w!("Av1Profile"), AmfVariantStruct::from_i64(1));
            set_prop(comp, w!("Av1FrameSize"), AmfVariantStruct::from_size(size.0, size.1))?;
            set_prop(comp, w!("Av1FrameRate"), AmfVariantStruct::from_rate(fps, 1))?;
            set_prop_opt(comp, w!("Av1GOPSize"), AmfVariantStruct::from_i64(i64::from(gop_frames)));
            set_prop_opt(comp, w!("Av1BPicturesPattern"), AmfVariantStruct::from_i64(0));
            set_prop_opt(comp, w!("Av1MaxConsecutiveBPictures"), AmfVariantStruct::from_i64(0));
            set_prop_opt(comp, w!("Av1HeaderInsertionMode"), AmfVariantStruct::from_i64(2));
            set_prop_opt(comp, w!("Av1OutputColorProfile"), AmfVariantStruct::from_i64(AMF_VIDEO_CONVERTER_COLOR_PROFILE_709));
            match rc {
                RateControl::Vbr { bitrate_bps } => {
                    let peak = bitrate_bps.saturating_mul(3) / 2;
                    set_prop(comp, w!("Av1RateControlMethod"), AmfVariantStruct::from_i64(2))?;
                    set_prop(comp, w!("Av1TargetBitrate"), AmfVariantStruct::from_i64(i64::from(bitrate_bps)))?;
                    set_prop_opt(comp, w!("Av1PeakBitrate"), AmfVariantStruct::from_i64(i64::from(peak)));
                    set_prop_opt(comp, w!("Av1VBVBufferSize"), AmfVariantStruct::from_i64(i64::from(bitrate_bps)));
                    set_prop_opt(comp, w!("Av1EnforceHRD"), AmfVariantStruct::from_bool(true));
                    set_prop_opt(comp, w!("Av1FillerData"), AmfVariantStruct::from_bool(false));
                    set_prop_opt(comp, w!("Av1AQMode"), AmfVariantStruct::from_i64(1));
                }
                RateControl::Cqp { qp, .. } => {
                    let q = i64::from((((qp.clamp(1, 51) - 1) * 255) / 50).clamp(1, 255));
                    set_prop_opt(comp, w!("Av1AQMode"), AmfVariantStruct::from_i64(0));
                    set_prop(comp, w!("Av1RateControlMethod"), AmfVariantStruct::from_i64(0))?;
                    set_prop(comp, w!("Av1QIndex_Intra"), AmfVariantStruct::from_i64(q))?;
                    set_prop(comp, w!("Av1QIndex_Inter"), AmfVariantStruct::from_i64(q))?;
                }
            }
        }
    }
    Ok(())
}

fn read_extra_data(comp: *mut c_void, codec: VideoCodec) -> Option<Vec<u8>> {
    let prop = match codec {
        VideoCodec::H264 => w!("ExtraData"),
        VideoCodec::HEVC => w!("HevcExtraData"),
        VideoCodec::AV1 => w!("Av1ExtraData"),
    };
    let comp_vtbl = unsafe { &*(*(comp as *const AmfComponent)).vtbl };
    let mut val = AmfVariantStruct::default();
    if unsafe { (comp_vtbl.get_property)(comp, prop.as_ptr(), &mut val) } != AMF_OK {
        return None;
    }
    let iface = val.as_interface()?;
    // GetProperty increments interface refcount via AMFVariantAssignInterface so wrap to release.
    let owned = unsafe { AmfPtr::from_raw(iface) }?;
    let mut buf_raw = ptr::null_mut();
    let iface_vtbl = unsafe { &*(*(owned.as_ptr() as *const AmfInterface)).vtbl };
    if unsafe { (iface_vtbl.query_interface)(owned.as_ptr(), &IID_AMF_BUFFER, &mut buf_raw) } != AMF_OK {
        return None;
    }
    let buf = unsafe { AmfPtr::from_raw(buf_raw) }?;
    let buf_vtbl = unsafe { &*(*(buf.as_ptr() as *const AmfBuffer)).vtbl };
    let size = unsafe { (buf_vtbl.get_size)(buf.as_ptr()) };
    let native = unsafe { (buf_vtbl.get_native)(buf.as_ptr()) };
    if size == 0 || native.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(native.cast::<u8>(), size) }.to_vec())
}

fn is_keyframe_output(data: *mut c_void, data_vtbl: &AmfDataVtbl, codec: VideoCodec) -> bool {
    let prop = match codec {
        VideoCodec::H264 => w!("OutputDataType"),
        VideoCodec::HEVC => w!("HevcOutputDataType"),
        VideoCodec::AV1 => w!("Av1OutputFrameType"),
    };
    let mut val = AmfVariantStruct::default();
    if unsafe { (data_vtbl.get_property)(data, prop.as_ptr(), &mut val) } != AMF_OK {
        return false;
    }
    let Some(kind) = val.as_i64() else {
        return false;
    };
    match codec {
        VideoCodec::H264 | VideoCodec::HEVC | VideoCodec::AV1 => kind == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::TICKS_PER_SECOND;
    use crate::win::mf::{Converter, Media, Mp4};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_SDK_VERSION, D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn amf_variant_constructors_encode_expected_discriminants() {
        assert_eq!(AmfVariantStruct::from_bool(true).ty, AMF_VARIANT_BOOL);
        assert_eq!(AmfVariantStruct::from_i64(42).as_i64(), Some(42));
        assert_eq!(AmfVariantStruct::from_size(1920, 1080).ty, AMF_VARIANT_SIZE);
        assert_eq!(AmfVariantStruct::from_rate(60, 1).ty, AMF_VARIANT_RATE);
    }

    #[test]
    fn amf_encodes_nv12_ring_when_amd_gpu_present() {
        const SIZE: (u32, u32) = (640, 360);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _media = Media::start().unwrap();
            let mut device = None;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .is_err()
            {
                return eprintln!("skipped, no GPU");
            }
            let device = device.unwrap();
            let mut amf = match AmfEncoder::open(
                &device,
                VideoCodec::H264,
                SIZE,
                60,
                RateControl::Vbr { bitrate_bps: 4_000_000 },
                2,
                EncoderPreset::Balanced,
            ) {
                Ok(a) => a,
                Err(e) => return eprintln!("skipped, AMF unavailable ({e})"),
            };

            let desc = D3D11_TEXTURE2D_DESC {
                Width: SIZE.0,
                Height: SIZE.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut canvas = None;
            device.CreateTexture2D(&desc, None, Some(&mut canvas)).unwrap();
            let canvas = canvas.unwrap();
            let converter = Converter::new(&device, &canvas, SIZE, SIZE, 8, false).unwrap();
            let textures = converter.textures();
            amf.bind_textures(&textures).unwrap();

            let step = TICKS_PER_SECOND / 60;
            let mut packets = Vec::new();
            for i in 0..10i64 {
                converter.convert(i as usize % textures.len()).unwrap();
                if i == 0 {
                    amf.force_keyframe();
                }
                loop {
                    match amf.next_event().unwrap() {
                        VideoEvent::NeedInput => break,
                        VideoEvent::HaveOutput => packets.extend(amf.pull().unwrap()),
                        VideoEvent::Drained | VideoEvent::Other => {}
                    }
                }
                amf.push(i as usize % textures.len(), i * step, step).unwrap();
            }
            amf.drain().unwrap();
            loop {
                match amf.next_event().unwrap() {
                    VideoEvent::HaveOutput => packets.extend(amf.pull().unwrap()),
                    VideoEvent::Drained => break,
                    _ => {}
                }
            }
            assert_eq!(packets.len(), 10);
            assert!(packets[0].key);
            let out_type = amf.output_type().unwrap();
            let path = std::env::temp_dir().join(format!("slimframes-amf-{}.mp4", std::process::id()));
            let mp4 = Mp4::create_replay(&path, &out_type, &[], 0).unwrap();
            for p in &packets {
                mp4.write(crate::media::Stream::Video, p).unwrap();
            }
            mp4.finish_replay().unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            assert!(bytes.windows(4).any(|w| w == b"avc1"));
        }
    }
}
