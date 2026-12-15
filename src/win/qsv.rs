//! Dynamic Intel QuickSync / oneVPL VDEnc encoder backed by `libmfx64-gen.dll` or `libmfxhw64.dll`.
//! Falls back to Media Foundation whenever Intel hardware or LowPower VDEnc is unavailable.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_DECODER, D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_READ,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_P8,
    DXGI_FORMAT_YUY2, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::IMFMediaType;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{HSTRING, Interface, PCWSTR, s, w};

use super::mf::{
    CodecSupport, VideoEvent, build_av1_codec_config_from_obu, build_encoded_video_type,
    default_mpeg2_profile,
};
use crate::config::{EncoderPreset, RateControl, VideoCodec};
use crate::media::Packet;

const INTEL_VENDOR_ID: u32 = 0x8086;
const ASYNC_DEPTH: usize = 4;
const MIN_SURFACE_POOL: usize = 32;

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

const MFX_ERR_NONE: i32 = 0;
const MFX_ERR_NOT_ENOUGH_BUFFER: i32 = -5;
const MFX_ERR_INVALID_HANDLE: i32 = -6;
const MFX_ERR_LOCK_MEMORY: i32 = -7;
const MFX_ERR_MEMORY_ALLOC: i32 = -4;
const MFX_ERR_UNSUPPORTED: i32 = -3;
const MFX_ERR_MORE_DATA: i32 = -10;
const MFX_ERR_MORE_SURFACE: i32 = -11;
const MFX_ERR_NULL_PTR: i32 = -2;
const MFX_WRN_IN_EXECUTION: i32 = 1;
const MFX_WRN_DEVICE_BUSY: i32 = 2;

const MFX_IMPL_HARDWARE: i32 = 0x0002;
const MFX_IMPL_HARDWARE_ANY: i32 = 0x0004;
const MFX_IMPL_HARDWARE2: i32 = 0x0005;
const MFX_IMPL_HARDWARE3: i32 = 0x0006;
const MFX_IMPL_HARDWARE4: i32 = 0x0007;
const MFX_IMPL_VIA_D3D11: i32 = 0x0300;

const MFX_HANDLE_D3D11_DEVICE: i32 = 3;
const MFX_ACCEL_MODE_VIA_D3D11: u32 = 0x0300;
const MFX_IOPATTERN_IN_VIDEO_MEMORY: u16 = 0x01;
const MFX_CODINGOPTION_UNKNOWN: u16 = 0x00;
const MFX_CODINGOPTION_ON: u16 = 0x10;
const MFX_CODINGOPTION_OFF: u16 = 0x20;

const MFX_FOURCC_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
const MFX_FOURCC_YUY2: u32 = fourcc(b'Y', b'U', b'Y', b'2');
const MFX_FOURCC_RGB4: u32 = fourcc(b'R', b'G', b'B', b'4');
const MFX_FOURCC_P8: u32 = 41;
const MFX_FOURCC_P010: u32 = fourcc(b'P', b'0', b'1', b'0');

const MFX_CODEC_AVC: u32 = fourcc(b'A', b'V', b'C', b' ');
const MFX_CODEC_HEVC: u32 = fourcc(b'H', b'E', b'V', b'C');
const MFX_CODEC_AV1: u32 = fourcc(b'A', b'V', b'1', b' ');

const MFX_PROFILE_AVC_HIGH: u16 = 100;
const MFX_PROFILE_HEVC_MAIN: u16 = 1;
const MFX_PROFILE_AV1_MAIN: u16 = 1;

const MFX_PICSTRUCT_PROGRESSIVE: u16 = 0x01;
const MFX_CHROMAFORMAT_YUV420: u16 = 1;
const MFX_TARGETUSAGE_BEST_QUALITY: u16 = 1;
const MFX_TARGETUSAGE_BALANCED: u16 = 4;
const MFX_TARGETUSAGE_BEST_SPEED: u16 = 7;
const MFX_RATECONTROL_VBR: u16 = 2;
const MFX_RATECONTROL_CQP: u16 = 3;

const MFX_FRAMETYPE_I: u16 = 0x0001;
const MFX_FRAMETYPE_REF: u16 = 0x0040;
const MFX_FRAMETYPE_IDR: u16 = 0x0080;

const MFX_MEMTYPE_SYSTEM_MEMORY: u16 = 0x0040;
const MFX_MEMTYPE_FROM_VPPIN: u16 = 0x0400;
const MFX_MEMTYPE_FROM_VPPOUT: u16 = 0x0800;
const MFX_MEMTYPE_VIDEO_MEMORY_PROCESSOR_TARGET: u16 = 0x0020;

const MFX_EXTBUFF_VIDEO_SIGNAL_INFO: u32 = fourcc(b'V', b'S', b'I', b'N');
const MFX_EXTBUFF_CODING_OPTION_SPSPPS: u32 = fourcc(b'C', b'O', b'S', b'P');
const MFX_EXTBUFF_AV1_BITSTREAM_PARAM: u32 = fourcc(b'A', b'1', b'B', b'S');

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfxHdlPair {
    first: *mut c_void,
    second: *mut c_void,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct MfxExtBuffer {
    buffer_id: u32,
    buffer_sz: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct MfxVersion {
    minor: u16,
    major: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
union MfxInitExt {
    ext: MfxInitExtStruct,
    reserved2: [u16; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxInitExtStruct {
    ext_param: *mut *mut MfxExtBuffer,
    num_ext_param: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxInitParam {
    implementation: i32,
    version: MfxVersion,
    external_threads: u16,
    ext: MfxInitExt,
    gpu_copy: u16,
    reserved: [u16; 21],
}

impl Default for MfxInitParam {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct MfxFrameId {
    temporal_id: u16,
    priority_id: u16,
    dependency_id: u16,
    quality_id: u16,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxFrameDims {
    width: u16,
    height: u16,
    crop_x: u16,
    crop_y: u16,
    crop_w: u16,
    crop_h: u16,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxBufferSize {
    buffer_size: u64,
    reserved5: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
union MfxFrameSizeUnion {
    dims: MfxFrameDims,
    buffer: MfxBufferSize,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxFrameInfo {
    reserved: [u32; 4],
    reserved4: u16,
    bit_depth_luma: u16,
    bit_depth_chroma: u16,
    shift: u16,
    frame_id: MfxFrameId,
    fourcc: u32,
    size: MfxFrameSizeUnion,
    frame_rate_ext_n: u32,
    frame_rate_ext_d: u32,
    reserved3: u16,
    aspect_ratio_w: u16,
    aspect_ratio_h: u16,
    pic_struct: u16,
    chroma_format: u16,
    reserved2: u16,
}

impl Default for MfxFrameInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameData {
    ext_param: *mut *mut MfxExtBuffer,
    num_ext_param: u16,
    reserved: [u16; 9],
    mem_type: u16,
    pitch_high: u16,
    time_stamp: u64,
    frame_order: u32,
    locked: u16,
    pitch: u16,
    y: *mut u8,
    uv: *mut u8,
    v: *mut u8,
    a: *mut u8,
    mem_id: *mut c_void,
    corrupted: u16,
    data_flag: u16,
}

impl Default for MfxFrameData {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameSurface1 {
    reserved: [u32; 4],
    info: MfxFrameInfo,
    data: MfxFrameData,
}

impl Default for MfxFrameSurface1 {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxInfoMfx {
    reserved: [u32; 7],
    low_power: u16,
    brc_param_multiplier: u16,
    frame_info: MfxFrameInfo,
    codec_id: u32,
    codec_profile: u16,
    codec_level: u16,
    num_thread: u16,
    target_usage: u16,
    gop_pic_size: u16,
    gop_ref_dist: u16,
    gop_opt_flag: u16,
    idr_interval: u16,
    rate_control_method: u16,
    initial_delay_or_qpi: u16,
    buffer_size_in_kb: u16,
    target_kbps_or_qpp: u16,
    max_kbps_or_qpb: u16,
    num_slice: u16,
    num_ref_frame: u16,
    encoded_order: u16,
}

impl Default for MfxInfoMfx {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxInfoVpp {
    reserved: [u32; 8],
    in_info: MfxFrameInfo,
    out_info: MfxFrameInfo,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
union MfxOrVpp {
    mfx: MfxInfoMfx,
    vpp: MfxInfoVpp,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxVideoParam {
    alloc_id: u32,
    reserved: [u32; 2],
    reserved3: u16,
    async_depth: u16,
    u: MfxOrVpp,
    protected: u16,
    io_pattern: u16,
    ext_param: *mut *mut MfxExtBuffer,
    num_ext_param: u16,
    reserved2: u16,
}

impl Default for MfxVideoParam {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxBitstream {
    reserved: [u32; 6],
    decode_time_stamp: i64,
    time_stamp: u64,
    data: *mut u8,
    data_offset: u32,
    data_length: u32,
    max_length: u32,
    pic_struct: u16,
    frame_type: u16,
    data_flag: u16,
    reserved2: u16,
}

impl Default for MfxBitstream {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxEncodeCtrl {
    header: MfxExtBuffer,
    reserved: [u32; 4],
    reserved1: u16,
    mfx_nal_unit_type: u16,
    skip_frame: u16,
    qp: u16,
    frame_type: u16,
    num_ext_param: u16,
    num_payload: u16,
    reserved2: u16,
    ext_param: *mut *mut MfxExtBuffer,
    payload: *mut *mut c_void,
}

impl Default for MfxEncodeCtrl {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxFrameAllocRequest {
    alloc_id: u32,
    reserved3: [u32; 3],
    info: MfxFrameInfo,
    mem_type: u16,
    num_frame_min: u16,
    num_frame_suggested: u16,
    reserved2: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameAllocResponse {
    alloc_id: u32,
    reserved: [u32; 3],
    mids: *mut *mut c_void,
    num_frame_actual: u16,
    reserved2: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameAllocator {
    reserved: [u32; 4],
    pthis: *mut c_void,
    alloc: unsafe extern "C" fn(*mut c_void, *mut MfxFrameAllocRequest, *mut MfxFrameAllocResponse) -> i32,
    lock: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut MfxFrameData) -> i32,
    unlock: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut MfxFrameData) -> i32,
    get_hdl: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32,
    free: unsafe extern "C" fn(*mut c_void, *mut MfxFrameAllocResponse) -> i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxExtCodingOptionSpsPps {
    header: MfxExtBuffer,
    sps_buffer: *mut u8,
    pps_buffer: *mut u8,
    sps_buf_size: u16,
    pps_buf_size: u16,
    sps_id: u16,
    pps_id: u16,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxExtVideoSignalInfo {
    header: MfxExtBuffer,
    video_format: u16,
    video_full_range: u16,
    colour_description_present: u16,
    colour_primaries: u16,
    transfer_characteristics: u16,
    matrix_coefficients: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfxInitializationParam {
    acceleration_mode: u32,
    reserved: [u16; 3],
    num_ext_param: u16,
    ext_param: *mut *mut MfxExtBuffer,
    vendor_impl_id: u32,
    reserved2: [u32; 3],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct MfxExtAv1BitstreamParam {
    header: MfxExtBuffer,
    write_ivf_headers: u16,
    reserved: [u16; 31],
}

const _: () = {
    assert!(size_of::<MfxExtBuffer>() == 8);
    assert!(size_of::<MfxInitParam>() == 80);
    assert!(offset_of!(MfxInitParam, implementation) == 0);
    assert!(offset_of!(MfxInitParam, version) == 4);
    assert!(offset_of!(MfxInitParam, external_threads) == 8);
    assert!(offset_of!(MfxInitParam, ext) == 16);
    assert!(offset_of!(MfxInitParam, gpu_copy) == 32);

    assert!(size_of::<MfxFrameId>() == 8);
    assert!(size_of::<MfxFrameInfo>() == 68);
    assert!(offset_of!(MfxFrameInfo, fourcc) == 32);
    assert!(offset_of!(MfxFrameInfo, size) == 36);
    assert!(offset_of!(MfxFrameInfo, frame_rate_ext_n) == 48);
    assert!(offset_of!(MfxFrameInfo, pic_struct) == 62);
    assert!(offset_of!(MfxFrameInfo, chroma_format) == 64);

    assert!(size_of::<MfxFrameData>() == 96);
    assert!(offset_of!(MfxFrameData, mem_type) == 28);
    assert!(offset_of!(MfxFrameData, time_stamp) == 32);
    assert!(offset_of!(MfxFrameData, y) == 48);
    assert!(offset_of!(MfxFrameData, uv) == 56);
    assert!(offset_of!(MfxFrameData, mem_id) == 80);
    assert!(offset_of!(MfxFrameData, data_flag) == 90);

    assert!(size_of::<MfxFrameSurface1>() == 184);
    assert!(offset_of!(MfxFrameSurface1, info) == 16);
    assert!(offset_of!(MfxFrameSurface1, data) == 88);

    assert!(size_of::<MfxInfoMfx>() == 136);
    assert!(offset_of!(MfxInfoMfx, low_power) == 28);
    assert!(offset_of!(MfxInfoMfx, frame_info) == 32);
    assert!(offset_of!(MfxInfoMfx, codec_id) == 100);
    assert!(offset_of!(MfxInfoMfx, codec_profile) == 104);
    assert!(offset_of!(MfxInfoMfx, target_usage) == 110);
    assert!(offset_of!(MfxInfoMfx, gop_pic_size) == 112);
    assert!(offset_of!(MfxInfoMfx, gop_ref_dist) == 114);
    assert!(offset_of!(MfxInfoMfx, rate_control_method) == 120);
    assert!(offset_of!(MfxInfoMfx, initial_delay_or_qpi) == 122);
    assert!(offset_of!(MfxInfoMfx, buffer_size_in_kb) == 124);
    assert!(offset_of!(MfxInfoMfx, target_kbps_or_qpp) == 126);
    assert!(offset_of!(MfxInfoMfx, max_kbps_or_qpb) == 128);
    assert!(offset_of!(MfxInfoMfx, num_slice) == 130);

    assert!(size_of::<MfxVideoParam>() == 208);
    assert!(offset_of!(MfxVideoParam, async_depth) == 14);
    assert!(offset_of!(MfxVideoParam, u) == 16);
    assert!(offset_of!(MfxVideoParam, io_pattern) == 186);
    assert!(offset_of!(MfxVideoParam, ext_param) == 192);
    assert!(offset_of!(MfxVideoParam, num_ext_param) == 200);

    assert!(size_of::<MfxBitstream>() == 72);
    assert!(offset_of!(MfxBitstream, decode_time_stamp) == 24);
    assert!(offset_of!(MfxBitstream, time_stamp) == 32);
    assert!(offset_of!(MfxBitstream, data) == 40);
    assert!(offset_of!(MfxBitstream, data_offset) == 48);
    assert!(offset_of!(MfxBitstream, data_length) == 52);
    assert!(offset_of!(MfxBitstream, max_length) == 56);
    assert!(offset_of!(MfxBitstream, pic_struct) == 60);
    assert!(offset_of!(MfxBitstream, frame_type) == 62);
    assert!(offset_of!(MfxBitstream, data_flag) == 64);

    assert!(size_of::<MfxEncodeCtrl>() == 56);
    assert!(offset_of!(MfxEncodeCtrl, frame_type) == 32);
    assert!(offset_of!(MfxEncodeCtrl, ext_param) == 40);

    assert!(size_of::<MfxFrameAllocRequest>() == 92);
    assert!(offset_of!(MfxFrameAllocRequest, info) == 16);
    assert!(offset_of!(MfxFrameAllocRequest, mem_type) == 84);
    assert!(offset_of!(MfxFrameAllocRequest, num_frame_min) == 86);
    assert!(offset_of!(MfxFrameAllocRequest, num_frame_suggested) == 88);

    assert!(size_of::<MfxFrameAllocResponse>() == 32);
    assert!(offset_of!(MfxFrameAllocResponse, mids) == 16);
    assert!(offset_of!(MfxFrameAllocResponse, num_frame_actual) == 24);

    assert!(size_of::<MfxFrameAllocator>() == 64);
    assert!(offset_of!(MfxFrameAllocator, pthis) == 16);
    assert!(offset_of!(MfxFrameAllocator, alloc) == 24);
    assert!(offset_of!(MfxFrameAllocator, lock) == 32);
    assert!(offset_of!(MfxFrameAllocator, unlock) == 40);
    assert!(offset_of!(MfxFrameAllocator, get_hdl) == 48);
    assert!(offset_of!(MfxFrameAllocator, free) == 56);

    assert!(size_of::<MfxExtCodingOptionSpsPps>() == 32);
    assert!(offset_of!(MfxExtCodingOptionSpsPps, sps_buffer) == 8);
    assert!(offset_of!(MfxExtCodingOptionSpsPps, pps_buffer) == 16);
    assert!(offset_of!(MfxExtCodingOptionSpsPps, sps_buf_size) == 24);
    assert!(offset_of!(MfxExtCodingOptionSpsPps, pps_buf_size) == 26);

    assert!(size_of::<MfxExtVideoSignalInfo>() == 20);
    assert!(offset_of!(MfxExtVideoSignalInfo, video_format) == 8);
    assert!(offset_of!(MfxExtVideoSignalInfo, colour_description_present) == 12);
    assert!(offset_of!(MfxExtVideoSignalInfo, matrix_coefficients) == 18);

    assert!(size_of::<MfxInitializationParam>() == 40);
    assert!(offset_of!(MfxInitializationParam, acceleration_mode) == 0);
    assert!(offset_of!(MfxInitializationParam, num_ext_param) == 10);
    assert!(offset_of!(MfxInitializationParam, ext_param) == 16);
    assert!(offset_of!(MfxInitializationParam, vendor_impl_id) == 24);

    assert!(size_of::<MfxExtAv1BitstreamParam>() == 72);
    assert!(offset_of!(MfxExtAv1BitstreamParam, write_ivf_headers) == 8);
};

type MfxSession = *mut c_void;
type MfxSyncPoint = *mut c_void;

type FnMfxInitialize = unsafe extern "C" fn(MfxInitializationParam, *mut MfxSession) -> i32;
type FnMfxInitEx = unsafe extern "C" fn(MfxInitParam, *mut MfxSession) -> i32;
type FnMfxClose = unsafe extern "C" fn(MfxSession) -> i32;
type FnMfxSetHandle = unsafe extern "C" fn(MfxSession, i32, *mut c_void) -> i32;
type FnMfxSetFrameAllocator = unsafe extern "C" fn(MfxSession, *mut MfxFrameAllocator) -> i32;
type FnMfxSyncOperation = unsafe extern "C" fn(MfxSession, MfxSyncPoint, u32) -> i32;
type FnMfxEncodeQuery = unsafe extern "C" fn(MfxSession, *mut MfxVideoParam, *mut MfxVideoParam) -> i32;
type FnMfxEncodeInit = unsafe extern "C" fn(MfxSession, *mut MfxVideoParam) -> i32;
type FnMfxEncodeGetParam = unsafe extern "C" fn(MfxSession, *mut MfxVideoParam) -> i32;
type FnMfxEncodeAsync = unsafe extern "C" fn(
    MfxSession,
    *mut MfxEncodeCtrl,
    *mut MfxFrameSurface1,
    *mut MfxBitstream,
    *mut MfxSyncPoint,
) -> i32;
type FnMfxEncodeClose = unsafe extern "C" fn(MfxSession) -> i32;

struct QsvApi {
    module: HMODULE,
    initialize: Option<FnMfxInitialize>,
    init_ex: Option<FnMfxInitEx>,
    close: FnMfxClose,
    set_handle: FnMfxSetHandle,
    set_allocator: FnMfxSetFrameAllocator,
    sync_op: FnMfxSyncOperation,
    encode_query: FnMfxEncodeQuery,
    encode_init: FnMfxEncodeInit,
    encode_get_param: FnMfxEncodeGetParam,
    encode_async: FnMfxEncodeAsync,
    encode_close: FnMfxEncodeClose,
}

impl Drop for QsvApi {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            let _ = unsafe { FreeLibrary(self.module) };
        }
    }
}

impl QsvApi {
    unsafe fn load_path(path: &Path) -> Result<Self, String> {
        let wide = HSTRING::from(path.as_os_str());
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
        let module = unsafe { LoadLibraryExW(&wide, None, flags) }.map_err(|e| e.to_string())?;
        let sym = |name: windows::core::PCSTR| -> Result<NonNull<c_void>, String> {
            let addr = unsafe { GetProcAddress(module, name) }
                .ok_or_else(|| format!("missing QSV symbol in {}", path.display()))?;
            Ok(NonNull::new(addr as *mut c_void).expect("GetProcAddress returned null"))
        };
        let opt_sym = |name: windows::core::PCSTR| -> Option<NonNull<c_void>> {
            unsafe { GetProcAddress(module, name) }.and_then(|addr| NonNull::new(addr as *mut c_void))
        };
        let loaded = (|| -> Result<Self, String> {
            unsafe {
                let initialize = opt_sym(s!("MFXInitialize"))
                    .map(|p| std::mem::transmute::<*mut c_void, FnMfxInitialize>(p.as_ptr()));
                let init_ex = opt_sym(s!("MFXInitEx"))
                    .map(|p| std::mem::transmute::<*mut c_void, FnMfxInitEx>(p.as_ptr()));
                if initialize.is_none() && init_ex.is_none() {
                    return Err(format!("missing MFXInitialize and MFXInitEx in {}", path.display()));
                }
                Ok(Self {
                    module,
                    initialize,
                    init_ex,
                    close: std::mem::transmute::<*mut c_void, FnMfxClose>(sym(s!("MFXClose"))?.as_ptr()),
                    set_handle: std::mem::transmute::<*mut c_void, FnMfxSetHandle>(sym(s!("MFXVideoCORE_SetHandle"))?.as_ptr()),
                    set_allocator: std::mem::transmute::<*mut c_void, FnMfxSetFrameAllocator>(sym(s!("MFXVideoCORE_SetFrameAllocator"))?.as_ptr()),
                    sync_op: std::mem::transmute::<*mut c_void, FnMfxSyncOperation>(sym(s!("MFXVideoCORE_SyncOperation"))?.as_ptr()),
                    encode_query: std::mem::transmute::<*mut c_void, FnMfxEncodeQuery>(sym(s!("MFXVideoENCODE_Query"))?.as_ptr()),
                    encode_init: std::mem::transmute::<*mut c_void, FnMfxEncodeInit>(sym(s!("MFXVideoENCODE_Init"))?.as_ptr()),
                    encode_get_param: std::mem::transmute::<*mut c_void, FnMfxEncodeGetParam>(sym(s!("MFXVideoENCODE_GetVideoParam"))?.as_ptr()),
                    encode_async: std::mem::transmute::<*mut c_void, FnMfxEncodeAsync>(sym(s!("MFXVideoENCODE_EncodeFrameAsync"))?.as_ptr()),
                    encode_close: std::mem::transmute::<*mut c_void, FnMfxEncodeClose>(sym(s!("MFXVideoENCODE_Close"))?.as_ptr()),
                })
            }
        })();
        if loaded.is_err() {
            let _ = unsafe { FreeLibrary(module) };
        }
        loaded
    }
}

const QSV_DLL_NAMES: [&str; 3] = ["libmfx64-gen.dll", "libmfx-gen.dll", "libmfxhw64.dll"];

fn discover_qsv_dlls() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    collect_driver_store_dirs(&mut dirs);
    collect_dispatch_dirs(&mut dirs);
    let mut sys = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut sys)) } as usize;
    if let Some(slice) = sys.get(..len).filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(String::from_utf16_lossy(slice)));
    }
    let mut out = Vec::new();
    for name in QSV_DLL_NAMES {
        for dir in &dirs {
            let candidate = dir.join(name);
            if candidate.is_file() && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn collect_driver_store_dirs(out: &mut Vec<PathBuf>) {
    let class_key = w!("SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}");
    let Some(root) = open_hklm_key(class_key) else { return };
    for sub in enum_subkeys(root) {
        let Some(key) = open_subkey(root, &sub) else { continue };
        let desc = read_reg_strings(key, w!("DriverDesc")).into_iter().next().unwrap_or_default();
        if desc.to_ascii_lowercase().contains("intel") {
            for val_name in [w!("UserModeDriverName"), w!("OpenGLDriverName")] {
                for dll in read_reg_strings(key, val_name) {
                    if let Some(parent) = Path::new(&dll).parent() {
                        out.push(parent.to_path_buf());
                    }
                }
            }
        }
        let _ = unsafe { RegCloseKey(key) };
    }
    let _ = unsafe { RegCloseKey(root) };
}

fn collect_dispatch_dirs(out: &mut Vec<PathBuf>) {
    for dispatch in [
        w!("SOFTWARE\\Intel\\oneVPL\\Dispatch"),
        w!("SOFTWARE\\Intel\\MediaSDK\\Dispatch"),
    ] {
        let Some(root) = open_hklm_key(dispatch) else { continue };
        for sub in enum_subkeys(root) {
            let Some(key) = open_subkey(root, &sub) else { continue };
            for path in read_reg_strings(key, w!("Path")) {
                let p = PathBuf::from(&path);
                if p.is_file() {
                    if let Some(parent) = p.parent() {
                        out.push(parent.to_path_buf());
                    }
                } else {
                    out.push(p);
                }
            }
            let _ = unsafe { RegCloseKey(key) };
        }
        let _ = unsafe { RegCloseKey(root) };
    }
}

fn open_hklm_key(path: PCWSTR) -> Option<HKEY> {
    let mut key = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path, Some(0), KEY_READ, &mut key) }.ok().ok()?;
    Some(key)
}

fn open_subkey(parent: HKEY, name: &[u16]) -> Option<HKEY> {
    let mut key = HKEY::default();
    unsafe { RegOpenKeyExW(parent, PCWSTR(name.as_ptr()), Some(0), KEY_READ, &mut key) }.ok().ok()?;
    Some(key)
}

fn enum_subkeys(key: HKEY) -> Vec<Vec<u16>> {
    let mut out = Vec::new();
    for index in 0.. {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        if unsafe { RegEnumKeyExW(key, index, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) }.is_err() {
            break;
        }
        let mut name = buf[..len as usize].to_vec();
        name.push(0);
        out.push(name);
    }
    out
}

fn read_reg_strings(key: HKEY, name: PCWSTR) -> Vec<String> {
    let mut kind = REG_VALUE_TYPE::default();
    let mut bytes = 0u32;
    if unsafe { RegQueryValueExW(key, name, None, Some(&mut kind), None, Some(&mut bytes)) }.is_err() || bytes < 2 {
        return Vec::new();
    }
    if kind != REG_SZ && kind != REG_EXPAND_SZ && kind != REG_MULTI_SZ {
        return Vec::new();
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    if unsafe { RegQueryValueExW(key, name, None, Some(&mut kind), Some(buf.as_mut_ptr().cast()), Some(&mut bytes)) }.is_err() {
        return Vec::new();
    }
    let words = &buf[..(bytes as usize / 2).min(buf.len())];
    words
        .split(|&w| w == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

struct MemSlot {
    resource: ID3D11Resource,
    stage: Option<ID3D11Texture2D>,
    is_buffer: bool,
    width: u32,
    height: u32,
}

struct AllocBatch {
    mids: Vec<*mut c_void>,
    _slots: Vec<Box<MemSlot>>,
}

struct AllocatorState {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    batches: Mutex<Vec<AllocBatch>>,
}

impl AllocatorState {
    fn new(device: &ID3D11Device) -> windows::core::Result<Self> {
        let context = unsafe { device.GetImmediateContext()? };
        Ok(Self {
            device: device.clone(),
            context,
            batches: Mutex::new(Vec::new()),
        })
    }
}

unsafe extern "C" fn alloc_cb(
    pthis: *mut c_void,
    request: *mut MfxFrameAllocRequest,
    response: *mut MfxFrameAllocResponse,
) -> i32 {
    if pthis.is_null() || request.is_null() || response.is_null() {
        return MFX_ERR_NULL_PTR;
    }
    let state = unsafe { &*(pthis as *const AllocatorState) };
    let req = unsafe { &*request };
    let resp = unsafe { &mut *response };

    if req.mem_type & MFX_MEMTYPE_SYSTEM_MEMORY != 0 {
        return MFX_ERR_UNSUPPORTED;
    }

    let fourcc_val = req.info.fourcc;
    let dxgi_format = match fourcc_val {
        MFX_FOURCC_NV12 => DXGI_FORMAT_NV12,
        MFX_FOURCC_RGB4 => DXGI_FORMAT_B8G8R8A8_UNORM,
        MFX_FOURCC_YUY2 => DXGI_FORMAT_YUY2,
        MFX_FOURCC_P8 => DXGI_FORMAT_P8,
        MFX_FOURCC_P010 => DXGI_FORMAT_P010,
        _ => return MFX_ERR_UNSUPPORTED,
    };

    let count = req.num_frame_suggested as usize;
    if count == 0 {
        return MFX_ERR_MEMORY_ALLOC;
    }
    let dims = unsafe { req.info.size.dims };
    let (w, h) = (dims.width as u32, dims.height as u32);
    let mut slots = Vec::with_capacity(count);
    let mut mids = Vec::with_capacity(count);

    if fourcc_val == MFX_FOURCC_P8 {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: w.saturating_mul(h).max(1),
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        for _ in 0..count {
            let mut buf: Option<ID3D11Buffer> = None;
            if unsafe { state.device.CreateBuffer(&desc, None, Some(&mut buf)) }.is_err() {
                return MFX_ERR_MEMORY_ALLOC;
            }
            let Ok(res) = buf.expect("CreateBuffer returned no buffer").cast::<ID3D11Resource>() else {
                return MFX_ERR_MEMORY_ALLOC;
            };
            let mut slot = Box::new(MemSlot { resource: res, stage: None, is_buffer: true, width: w, height: h });
            mids.push((&raw mut *slot).cast::<c_void>());
            slots.push(slot);
        }
    } else {
        let mut bind = D3D11_BIND_DECODER.0 as u32;
        if (req.mem_type & MFX_MEMTYPE_FROM_VPPIN != 0 && dxgi_format == DXGI_FORMAT_B8G8R8A8_UNORM)
            || (req.mem_type & (MFX_MEMTYPE_FROM_VPPOUT | MFX_MEMTYPE_VIDEO_MEMORY_PROCESSOR_TARGET) != 0)
        {
            bind = D3D11_BIND_RENDER_TARGET.0 as u32;
        }
        if dxgi_format == DXGI_FORMAT_P8 {
            bind = 0;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        for _ in 0..count {
            let mut tex: Option<ID3D11Texture2D> = None;
            if unsafe { state.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.is_err() {
                return MFX_ERR_MEMORY_ALLOC;
            }
            let Ok(res) = tex.expect("CreateTexture2D returned no texture").cast::<ID3D11Resource>() else {
                return MFX_ERR_MEMORY_ALLOC;
            };
            let mut slot = Box::new(MemSlot { resource: res, stage: None, is_buffer: false, width: w, height: h });
            mids.push((&raw mut *slot).cast::<c_void>());
            slots.push(slot);
        }
    }

    let mut batch = AllocBatch { mids, _slots: slots };
    resp.mids = batch.mids.as_mut_ptr();
    resp.num_frame_actual = batch.mids.len() as u16;
    state.batches.lock().unwrap().push(batch);
    MFX_ERR_NONE
}

unsafe extern "C" fn lock_cb(pthis: *mut c_void, mid: *mut c_void, ptr_out: *mut MfxFrameData) -> i32 {
    if pthis.is_null() || mid.is_null() || ptr_out.is_null() {
        return MFX_ERR_LOCK_MEMORY;
    }
    let state = unsafe { &*(pthis as *const AllocatorState) };
    let slot = unsafe { &mut *(mid as *mut MemSlot) };
    let data = unsafe { &mut *ptr_out };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();

    if slot.is_buffer {
        if unsafe { state.context.Map(&slot.resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return MFX_ERR_LOCK_MEMORY;
        }
        data.pitch = mapped.RowPitch as u16;
        data.y = mapped.pData.cast();
        data.uv = ptr::null_mut();
        data.v = ptr::null_mut();
        return MFX_ERR_NONE;
    }

    let Ok(tex) = slot.resource.cast::<ID3D11Texture2D>() else {
        return MFX_ERR_LOCK_MEMORY;
    };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut desc) };
    if slot.stage.is_none() {
        let stage_desc = D3D11_TEXTURE2D_DESC {
            Width: slot.width,
            Height: slot.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut stage = None;
        if unsafe { state.device.CreateTexture2D(&stage_desc, None, Some(&mut stage)) }.is_err() {
            return MFX_ERR_LOCK_MEMORY;
        }
        slot.stage = stage;
    }
    let Some(stage) = slot.stage.as_ref() else {
        return MFX_ERR_LOCK_MEMORY;
    };
    unsafe { state.context.CopySubresourceRegion(stage, 0, 0, 0, 0, &tex, 0, None) };
    if unsafe { state.context.Map(stage, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
        return MFX_ERR_LOCK_MEMORY;
    }
    let base = mapped.pData.cast::<u8>();
    data.pitch = mapped.RowPitch as u16;
    match desc.Format {
        DXGI_FORMAT_NV12 => {
            data.y = base;
            data.uv = unsafe { base.add((desc.Height * mapped.RowPitch) as usize) };
            data.v = unsafe { data.uv.add(1) };
        }
        DXGI_FORMAT_B8G8R8A8_UNORM => {
            data.y = base;
            data.uv = unsafe { base.add(1) };
            data.v = unsafe { base.add(2) };
            data.a = unsafe { base.add(3) };
        }
        DXGI_FORMAT_P8 => {
            data.y = base;
            data.uv = ptr::null_mut();
            data.v = ptr::null_mut();
        }
        _ => {
            unsafe { state.context.Unmap(stage, 0) };
            return MFX_ERR_LOCK_MEMORY;
        }
    }
    MFX_ERR_NONE
}

unsafe extern "C" fn unlock_cb(pthis: *mut c_void, mid: *mut c_void, ptr_out: *mut MfxFrameData) -> i32 {
    if pthis.is_null() || mid.is_null() {
        return MFX_ERR_LOCK_MEMORY;
    }
    let state = unsafe { &*(pthis as *const AllocatorState) };
    let slot = unsafe { &mut *(mid as *mut MemSlot) };
    if slot.is_buffer {
        unsafe { state.context.Unmap(&slot.resource, 0) };
    } else if let Some(stage) = slot.stage.as_ref() {
        unsafe { state.context.Unmap(stage, 0) };
    }
    if !ptr_out.is_null() {
        let data = unsafe { &mut *ptr_out };
        data.pitch = 0;
        data.y = ptr::null_mut();
        data.uv = ptr::null_mut();
        data.v = ptr::null_mut();
        data.a = ptr::null_mut();
    }
    MFX_ERR_NONE
}

unsafe extern "C" fn get_hdl_cb(_pthis: *mut c_void, mid: *mut c_void, handle: *mut *mut c_void) -> i32 {
    if mid.is_null() || handle.is_null() {
        return MFX_ERR_INVALID_HANDLE;
    }
    let slot = unsafe { &*(mid as *const MemSlot) };
    let pair = unsafe { &mut *(handle.cast::<MfxHdlPair>()) };
    pair.first = slot.resource.as_raw();
    pair.second = ptr::null_mut();
    MFX_ERR_NONE
}

unsafe extern "C" fn free_cb(pthis: *mut c_void, response: *mut MfxFrameAllocResponse) -> i32 {
    if pthis.is_null() || response.is_null() {
        return MFX_ERR_NULL_PTR;
    }
    let state = unsafe { &*(pthis as *const AllocatorState) };
    let resp = unsafe { &mut *response };
    if !resp.mids.is_null() {
        let mut batches = state.batches.lock().unwrap();
        if let Some(pos) = batches.iter().position(|b| b.mids.as_ptr() == resp.mids) {
            batches.swap_remove(pos);
        }
        resp.mids = ptr::null_mut();
    }
    MFX_ERR_NONE
}

struct Task {
    syncp: MfxSyncPoint,
    bs: MfxBitstream,
    buf: Vec<u8>,
    pts: i64,
    duration: i64,
}

impl Task {
    fn new(buf_size: usize) -> Self {
        let mut buf = vec![0u8; buf_size];
        let mut bs = MfxBitstream::default();
        bs.data = buf.as_mut_ptr();
        bs.max_length = buf.len() as u32;
        Self { syncp: ptr::null_mut(), bs, buf, pts: 0, duration: 0 }
    }

    fn reset_buffer(&mut self) {
        self.bs.data = self.buf.as_mut_ptr();
        self.bs.max_length = self.buf.len() as u32;
        self.bs.data_offset = 0;
        self.bs.data_length = 0;
        self.bs.frame_type = 0;
        self.syncp = ptr::null_mut();
    }
}

pub struct QsvEncoder {
    api: QsvApi,
    session: MfxSession,
    encode_open: bool,
    _alloc_state: Box<AllocatorState>,
    _allocator: Box<MfxFrameAllocator>,
    input_slots: Vec<Box<MemSlot>>,
    surfaces: Vec<MfxFrameSurface1>,
    surface_info: MfxFrameInfo,
    tasks: Vec<Task>,
    free_tasks: VecDeque<usize>,
    pending: VecDeque<usize>,
    input_ready_emitted: bool,
    draining: bool,
    drain_eof: bool,
    force_keyframe: bool,
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    nominal_bitrate: u32,
    output_media_type: Option<IMFMediaType>,
    pub name: String,
    _device: ID3D11Device,
}

unsafe impl Send for QsvEncoder {}

impl QsvEncoder {
    /// Opens an Intel QuickSync / oneVPL LowPower (VDEnc) hardware session on `device`, returning
    /// `Err` whenever the GPU is not Intel, LowPower VDEnc fails validation, or runtimes are absent.
    pub fn open(
        device: &ID3D11Device,
        codec: VideoCodec,
        size: (u32, u32),
        fps: u32,
        rate_control: RateControl,
        gop_seconds: u32,
        preset: EncoderPreset,
    ) -> Result<Self, String> {
        let adapter = unsafe {
            device
                .cast::<IDXGIDevice>()
                .map_err(|e| e.to_string())?
                .GetAdapter()
                .map_err(|e| e.to_string())?
        };
        let desc = unsafe { adapter.GetDesc().map_err(|e| e.to_string())? };
        if desc.VendorId != INTEL_VENDOR_ID {
            return Err("not an Intel GPU".into());
        }
        let codec_id = match codec {
            VideoCodec::H264 => MFX_CODEC_AVC,
            VideoCodec::HEVC => MFX_CODEC_HEVC,
            VideoCodec::AV1 => MFX_CODEC_AV1,
        };

        let mt = unsafe {
            device
                .GetImmediateContext()
                .map_err(|e| e.to_string())?
                .cast::<ID3D11Multithread>()
                .map_err(|e| e.to_string())?
        };
        let _ = unsafe { mt.SetMultithreadProtected(true) };

        let adapter_index = dxgi_adapter_index(&adapter, desc.AdapterLuid);
        let (api, session, used_onevpl) = open_api_and_session(device, adapter_index)?;
        let alloc_state = Box::new(AllocatorState::new(device).map_err(|e| e.to_string())?);
        let allocator = Box::new(MfxFrameAllocator {
            reserved: [0; 4],
            pthis: (&raw const *alloc_state) as *mut c_void,
            alloc: alloc_cb,
            lock: lock_cb,
            unlock: unlock_cb,
            get_hdl: get_hdl_cb,
            free: free_cb,
        });

        let nominal_bitrate = match rate_control {
            RateControl::Vbr { bitrate_bps } => bitrate_bps,
            RateControl::Cqp { nominal_bitrate_bps, .. } => nominal_bitrate_bps,
        };
        let label = if used_onevpl {
            "Intel oneVPL VDEnc (LowPower)"
        } else {
            "Intel QuickSync VDEnc (LowPower)"
        };
        let mut enc = Self {
            api,
            session,
            encode_open: false,
            _alloc_state: alloc_state,
            _allocator: allocator,
            input_slots: Vec::new(),
            surfaces: Vec::new(),
            surface_info: MfxFrameInfo::default(),
            tasks: Vec::new(),
            free_tasks: VecDeque::new(),
            pending: VecDeque::new(),
            input_ready_emitted: false,
            draining: false,
            drain_eof: false,
            force_keyframe: false,
            codec,
            size,
            fps,
            nominal_bitrate,
            output_media_type: None,
            name: String::from(label),
            _device: device.clone(),
        };

        let alloc_ptr = (&raw mut *enc._allocator) as *mut MfxFrameAllocator;
        let sts = unsafe { (enc.api.set_allocator)(enc.session, alloc_ptr) };
        if sts != MFX_ERR_NONE {
            return Err(format!("MFXVideoCORE_SetFrameAllocator failed ({sts})"));
        }

        let aligned_w = size.0.next_multiple_of(16) as u16;
        let aligned_h = size.1.next_multiple_of(16) as u16;
        let mut params = build_params(codec_id, size, (aligned_w, aligned_h), fps, rate_control, gop_seconds, preset);
        let mut vsi = MfxExtVideoSignalInfo {
            header: MfxExtBuffer {
                buffer_id: MFX_EXTBUFF_VIDEO_SIGNAL_INFO,
                buffer_sz: size_of::<MfxExtVideoSignalInfo>() as u32,
            },
            video_format: 5,
            video_full_range: 0,
            colour_description_present: 1,
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
        };
        let mut av1_bs = MfxExtAv1BitstreamParam {
            header: MfxExtBuffer {
                buffer_id: MFX_EXTBUFF_AV1_BITSTREAM_PARAM,
                buffer_sz: size_of::<MfxExtAv1BitstreamParam>() as u32,
            },
            write_ivf_headers: MFX_CODINGOPTION_OFF,
            reserved: [0; 31],
        };
        let mut ext_init = [(&raw mut vsi).cast::<MfxExtBuffer>(), (&raw mut av1_bs).cast::<MfxExtBuffer>()];
        let ext_len = if codec == VideoCodec::AV1 { 2 } else { 1 };
        params.ext_param = ext_init.as_mut_ptr();
        params.num_ext_param = ext_len;

        let mut queried = params;
        let sts = unsafe { (enc.api.encode_query)(enc.session, &mut params, &mut queried) };
        if sts < MFX_ERR_NONE {
            return Err(format!("QSV LowPower query rejected codec ({sts})"));
        }
        let q_low_power = unsafe { queried.u.mfx.low_power };
        if !low_power_accepted(codec, q_low_power) {
            return Err(format!("QSV query disabled LowPower ({q_low_power})"));
        }

        let sts = unsafe { (enc.api.encode_init)(enc.session, &mut params) };
        if sts < MFX_ERR_NONE {
            return Err(format!("MFXVideoENCODE_Init failed ({sts})"));
        }
        enc.encode_open = true;

        let mut sps_buf = [0u8; 512];
        let mut pps_buf = [0u8; 512];
        let mut sps_pps = MfxExtCodingOptionSpsPps {
            header: MfxExtBuffer {
                buffer_id: MFX_EXTBUFF_CODING_OPTION_SPSPPS,
                buffer_sz: size_of::<MfxExtCodingOptionSpsPps>() as u32,
            },
            sps_buffer: sps_buf.as_mut_ptr(),
            pps_buffer: pps_buf.as_mut_ptr(),
            sps_buf_size: sps_buf.len() as u16,
            pps_buf_size: pps_buf.len() as u16,
            sps_id: 0,
            pps_id: 0,
        };
        let mut actual = params;
        let mut ext_get = [(&raw mut sps_pps).cast::<MfxExtBuffer>()];
        if codec != VideoCodec::AV1 {
            actual.ext_param = ext_get.as_mut_ptr();
            actual.num_ext_param = ext_get.len() as u16;
        } else {
            actual.ext_param = ptr::null_mut();
            actual.num_ext_param = 0;
        }

        let sts = unsafe { (enc.api.encode_get_param)(enc.session, &mut actual) };
        if sts < MFX_ERR_NONE {
            return Err(format!("MFXVideoENCODE_GetVideoParam failed ({sts})"));
        }
        let actual_low_power = unsafe { actual.u.mfx.low_power };
        if !low_power_accepted(codec, actual_low_power) {
            return Err(format!("QSV Init fell back from LowPower VDEnc ({actual_low_power})"));
        }
        enc.surface_info = unsafe { actual.u.mfx.frame_info };

        if codec != VideoCodec::AV1 {
            let mut seq_header = Vec::with_capacity(sps_pps.sps_buf_size as usize + sps_pps.pps_buf_size as usize);
            seq_header.extend_from_slice(&sps_buf[..sps_pps.sps_buf_size as usize]);
            seq_header.extend_from_slice(&pps_buf[..sps_pps.pps_buf_size as usize]);
            enc.output_media_type = Some(
                build_encoded_video_type(
                    codec,
                    size,
                    fps,
                    nominal_bitrate,
                    Some(default_mpeg2_profile(codec)),
                    &seq_header,
                )
                .map_err(|e| e.to_string())?,
            );
        }

        let bs_bytes = (size.0 as usize * size.1 as usize * 3 / 2).max(2 * 1024 * 1024);
        for i in 0..ASYNC_DEPTH {
            enc.tasks.push(Task::new(bs_bytes));
            enc.free_tasks.push_back(i);
        }
        Ok(enc)
    }

    /// Probes Intel QuickSync / oneVPL VDEnc support on `device` across H.264, HEVC, and AV1.
    pub fn probe_adapter(device: &ID3D11Device) -> Option<CodecSupport> {
        let desc = unsafe {
            device
                .cast::<IDXGIDevice>()
                .ok()?
                .GetAdapter()
                .ok()?
                .GetDesc()
                .ok()?
        };
        if desc.VendorId != INTEL_VENDOR_ID {
            return None;
        }
        let probe_codec = |codec| {
            Self::open(
                device,
                codec,
                (640, 360),
                60,
                RateControl::Vbr { bitrate_bps: 4_000_000 },
                2,
                EncoderPreset::Balanced,
            )
            .is_ok()
        };
        Some(CodecSupport {
            h264: probe_codec(VideoCodec::H264),
            hevc: probe_codec(VideoCodec::HEVC),
            av1: probe_codec(VideoCodec::AV1),
        })
    }

    /// Binds the converter's 16-aligned NV12 D3D11 textures to QSV surface descriptors.
    pub fn bind_textures(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), String> {
        self.input_slots.clear();
        self.surfaces.clear();
        if textures.is_empty() {
            return Err("no NV12 textures to bind".into());
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { textures[0].GetDesc(&mut desc) };
        let mut frame_info = self.surface_info;
        frame_info.fourcc = MFX_FOURCC_NV12;
        unsafe {
            frame_info.size.dims.width = desc.Width as u16;
            frame_info.size.dims.height = desc.Height as u16;
            if frame_info.size.dims.crop_w == 0 {
                frame_info.size.dims.crop_w = desc.Width as u16;
            }
            if frame_info.size.dims.crop_h == 0 {
                frame_info.size.dims.crop_h = desc.Height as u16;
            }
        }

        for tex in textures {
            let res = tex.cast::<ID3D11Resource>().map_err(|e| e.to_string())?;
            let slot = Box::new(MemSlot {
                resource: res,
                stage: None,
                is_buffer: false,
                width: desc.Width,
                height: desc.Height,
            });
            self.input_slots.push(slot);
        }

        let pool_len = self.input_slots.len().max(MIN_SURFACE_POOL);
        self.surfaces.resize_with(pool_len, MfxFrameSurface1::default);
        for (i, surf) in self.surfaces.iter_mut().enumerate() {
            surf.info = frame_info;
            let slot = &self.input_slots[i % self.input_slots.len()];
            surf.data.mem_id = (&raw const **slot) as *mut c_void;
        }
        Ok(())
    }

    pub fn next_event(&mut self) -> Result<VideoEvent, String> {
        if self.draining {
            self.try_drain_step()?;
            let Some(&idx) = self.pending.front() else {
                return Ok(VideoEvent::Drained);
            };
            let sts = unsafe { (self.api.sync_op)(self.session, self.tasks[idx].syncp, 5_000) };
            if sts < MFX_ERR_NONE {
                return Err(format!("MFXVideoCORE_SyncOperation failed ({sts})"));
            }
            return Ok(VideoEvent::HaveOutput);
        }
        if let Some(&idx) = self.pending.front() {
            let sts = unsafe { (self.api.sync_op)(self.session, self.tasks[idx].syncp, 0) };
            if sts == MFX_ERR_NONE {
                return Ok(VideoEvent::HaveOutput);
            }
            if sts != MFX_WRN_IN_EXECUTION && sts < MFX_ERR_NONE {
                return Err(format!("MFXVideoCORE_SyncOperation poll failed ({sts})"));
            }
        }
        if !self.free_tasks.is_empty() {
            self.input_ready_emitted = true;
            return Ok(VideoEvent::NeedInput);
        }
        let Some(&idx) = self.pending.front() else {
            self.input_ready_emitted = true;
            return Ok(VideoEvent::NeedInput);
        };
        let sts = unsafe { (self.api.sync_op)(self.session, self.tasks[idx].syncp, 5_000) };
        if sts < MFX_ERR_NONE {
            return Err(format!("MFXVideoCORE_SyncOperation failed ({sts})"));
        }
        Ok(VideoEvent::HaveOutput)
    }

    pub fn try_next_event(&mut self) -> Result<Option<VideoEvent>, String> {
        if self.draining {
            self.try_drain_step()?;
        }
        if let Some(&idx) = self.pending.front() {
            let sts = unsafe { (self.api.sync_op)(self.session, self.tasks[idx].syncp, 0) };
            if sts == MFX_ERR_NONE {
                return Ok(Some(VideoEvent::HaveOutput));
            }
            if sts != MFX_WRN_IN_EXECUTION && sts < MFX_ERR_NONE {
                return Err(format!("MFXVideoCORE_SyncOperation poll failed ({sts})"));
            }
        }
        if self.draining && self.drain_eof && self.pending.is_empty() {
            return Ok(Some(VideoEvent::Drained));
        }
        if !self.draining && !self.input_ready_emitted && !self.free_tasks.is_empty() {
            self.input_ready_emitted = true;
            return Ok(Some(VideoEvent::NeedInput));
        }
        Ok(None)
    }

    pub fn push(&mut self, slot: usize, time: i64, duration: i64) -> Result<(), String> {
        self.input_ready_emitted = false;
        let task_idx = self.free_tasks.pop_front().ok_or("QSV task pool exhausted")?;
        let surf_idx = self.pick_unlocked_surface(slot)?;
        let surf_ptr = (&raw mut self.surfaces[surf_idx]) as *mut MfxFrameSurface1;
        unsafe {
            (*surf_ptr).data.time_stamp = time.max(0) as u64;
        }
        let mut ctrl = MfxEncodeCtrl::default();
        let ctrl_ptr = if std::mem::take(&mut self.force_keyframe) {
            ctrl.frame_type = MFX_FRAMETYPE_I | MFX_FRAMETYPE_REF | MFX_FRAMETYPE_IDR;
            &raw mut ctrl
        } else {
            ptr::null_mut()
        };

        self.tasks[task_idx].reset_buffer();
        self.tasks[task_idx].pts = time;
        self.tasks[task_idx].duration = duration;

        for _retry in 0..8 {
            let bs_ptr = (&raw mut self.tasks[task_idx].bs) as *mut MfxBitstream;
            let sync_ptr = (&raw mut self.tasks[task_idx].syncp) as *mut MfxSyncPoint;
            let sts = unsafe { (self.api.encode_async)(self.session, ctrl_ptr, surf_ptr, bs_ptr, sync_ptr) };
            match sts {
                MFX_ERR_NONE => {
                    self.pending.push_back(task_idx);
                    return Ok(());
                }
                MFX_WRN_DEVICE_BUSY => {
                    thread::sleep(Duration::from_millis(1));
                }
                MFX_ERR_NOT_ENOUGH_BUFFER => {
                    let next_len = self.tasks[task_idx].buf.len() * 2;
                    self.tasks[task_idx].buf.resize(next_len, 0);
                    self.tasks[task_idx].reset_buffer();
                }
                MFX_ERR_MORE_DATA => {
                    self.free_tasks.push_back(task_idx);
                    return Ok(());
                }
                s if s > 0 && !self.tasks[task_idx].syncp.is_null() => {
                    self.pending.push_back(task_idx);
                    return Ok(());
                }
                err => {
                    self.free_tasks.push_back(task_idx);
                    return Err(format!("MFXVideoENCODE_EncodeFrameAsync failed ({err})"));
                }
            }
        }
        self.free_tasks.push_back(task_idx);
        Err("QSV stayed busy after retries".into())
    }

    pub fn pull(&mut self) -> Result<Option<Packet>, String> {
        let Some(&idx) = self.pending.front() else {
            return Ok(None);
        };
        let sts = unsafe { (self.api.sync_op)(self.session, self.tasks[idx].syncp, 0) };
        if sts == MFX_WRN_IN_EXECUTION {
            return Ok(None);
        }
        if sts < MFX_ERR_NONE {
            return Err(format!("MFXVideoCORE_SyncOperation failed ({sts})"));
        }
        self.pending.pop_front();
        let task = &mut self.tasks[idx];
        let start = task.bs.data_offset as usize;
        let len = task.bs.data_length as usize;
        let bytes: Arc<[u8]> = task.buf[start..start + len].into();
        let key = if self.codec == VideoCodec::AV1 {
            (task.bs.frame_type & (MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_I)) != 0
        } else {
            (task.bs.frame_type & MFX_FRAMETYPE_IDR) != 0
        };
        let packet = Packet { data: bytes, time: task.pts, duration: task.duration, key };
        self.free_tasks.push_back(idx);
        if self.output_media_type.is_none() && self.codec == VideoCodec::AV1 && key {
            if let Some(av1c) = build_av1_codec_config_from_obu(&packet.data) {
                self.output_media_type = Some(
                    build_encoded_video_type(
                        VideoCodec::AV1,
                        self.size,
                        self.fps,
                        self.nominal_bitrate,
                        Some(default_mpeg2_profile(VideoCodec::AV1)),
                        &av1c,
                    )
                    .map_err(|e| e.to_string())?,
                );
            }
        }
        Ok(Some(packet))
    }

    pub fn force_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn drain(&mut self) -> Result<(), String> {
        self.draining = true;
        self.try_drain_step()
    }

    fn try_drain_step(&mut self) -> Result<(), String> {
        while !self.drain_eof {
            let Some(task_idx) = self.free_tasks.pop_front() else { break };
            self.tasks[task_idx].reset_buffer();
            let bs_ptr = (&raw mut self.tasks[task_idx].bs) as *mut MfxBitstream;
            let sync_ptr = (&raw mut self.tasks[task_idx].syncp) as *mut MfxSyncPoint;
            let sts = unsafe { (self.api.encode_async)(self.session, ptr::null_mut(), ptr::null_mut(), bs_ptr, sync_ptr) };
            match sts {
                MFX_ERR_NONE => {
                    self.pending.push_back(task_idx);
                }
                MFX_WRN_DEVICE_BUSY => {
                    self.free_tasks.push_front(task_idx);
                    thread::sleep(Duration::from_millis(1));
                }
                MFX_ERR_MORE_DATA | MFX_ERR_MORE_SURFACE => {
                    self.free_tasks.push_back(task_idx);
                    self.drain_eof = true;
                    break;
                }
                s if s > 0 && !self.tasks[task_idx].syncp.is_null() => {
                    self.pending.push_back(task_idx);
                }
                _ => {
                    self.free_tasks.push_back(task_idx);
                    self.drain_eof = true;
                    break;
                }
            }
        }
        Ok(())
    }

    pub fn output_type(&self) -> Result<IMFMediaType, String> {
        self.output_media_type
            .clone()
            .ok_or_else(|| String::from("AV1 sequence header not yet produced"))
    }

    fn pick_unlocked_surface(&mut self, slot: usize) -> Result<usize, String> {
        let len = self.input_slots.len();
        if len == 0 {
            return Err("QSV input textures not bound".into());
        }
        let target_mem_id = (&raw const *self.input_slots[slot % len]) as *mut c_void;
        if let Some(i) = self.surfaces.iter().position(|s| s.data.mem_id == target_mem_id && s.data.locked == 0) {
            return Ok(i);
        }
        if let Some(i) = self.surfaces.iter().position(|s| s.data.locked == 0) {
            self.surfaces[i].data.mem_id = target_mem_id;
            return Ok(i);
        }
        Err("all QSV input surfaces locked".into())
    }
}

impl Drop for QsvEncoder {
    fn drop(&mut self) {
        for idx in self.pending.drain(..) {
            if !self.tasks[idx].syncp.is_null() {
                let _ = unsafe { (self.api.sync_op)(self.session, self.tasks[idx].syncp, 2_000) };
            }
        }
        if self.encode_open {
            let _ = unsafe { (self.api.encode_close)(self.session) };
        }
        if !self.session.is_null() {
            let _ = unsafe { (self.api.close)(self.session) };
        }
    }
}

fn low_power_accepted(codec: VideoCodec, low_power: u16) -> bool {
    match codec {
        VideoCodec::AV1 => low_power == MFX_CODINGOPTION_ON || low_power == MFX_CODINGOPTION_UNKNOWN,
        VideoCodec::H264 | VideoCodec::HEVC => low_power == MFX_CODINGOPTION_ON,
    }
}

fn dxgi_adapter_index(adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter, target_luid: windows::Win32::Foundation::LUID) -> Option<usize> {
    let factory: IDXGIFactory1 = unsafe { adapter.GetParent().ok()? };
    for index in 0..16u32 {
        let Ok(cand) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(desc) = (unsafe { cand.GetDesc1() }) else {
            continue;
        };
        if desc.AdapterLuid == target_luid {
            return Some(index as usize);
        }
    }
    None
}

fn open_api_and_session(
    device: &ID3D11Device,
    adapter_index: Option<usize>,
) -> Result<(QsvApi, MfxSession, bool), String> {
    let mut last = String::from("Intel QuickSync runtime not found");
    for path in discover_qsv_dlls() {
        let api = match unsafe { QsvApi::load_path(&path) } {
            Ok(api) => api,
            Err(e) => {
                last = e;
                continue;
            }
        };
        if let Some(initialize) = api.initialize {
            let mut session: MfxSession = ptr::null_mut();
            let par = MfxInitializationParam {
                acceleration_mode: MFX_ACCEL_MODE_VIA_D3D11,
                ..Default::default()
            };
            let sts = unsafe { initialize(par, &mut session) };
            if sts >= MFX_ERR_NONE && !session.is_null() {
                let hsts = unsafe { (api.set_handle)(session, MFX_HANDLE_D3D11_DEVICE, device.as_raw()) };
                if hsts == MFX_ERR_NONE {
                    return Ok((api, session, true));
                }
                let _ = unsafe { (api.close)(session) };
                if api.init_ex.is_none() {
                    last = format!("MFXVideoCORE_SetHandle failed ({hsts})");
                    continue;
                }
            } else if api.init_ex.is_none() {
                last = format!("MFXInitialize failed ({sts})");
                continue;
            }
        }
        match init_session_ex(&api, adapter_index) {
            Ok(session) => {
                let hsts = unsafe { (api.set_handle)(session, MFX_HANDLE_D3D11_DEVICE, device.as_raw()) };
                if hsts == MFX_ERR_NONE {
                    return Ok((api, session, false));
                }
                let _ = unsafe { (api.close)(session) };
                last = format!("MFXVideoCORE_SetHandle failed ({hsts})");
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn init_session_ex(api: &QsvApi, adapter_index: Option<usize>) -> Result<MfxSession, String> {
    let Some(init_ex) = api.init_ex else {
        return Err("MFXInitEx missing in runtime DLL".into());
    };
    let mut last_sts = MFX_ERR_UNSUPPORTED;
    let ordered: [i32; 5] = match adapter_index {
        Some(1) => [MFX_IMPL_HARDWARE2, MFX_IMPL_HARDWARE, MFX_IMPL_HARDWARE3, MFX_IMPL_HARDWARE4, MFX_IMPL_HARDWARE_ANY],
        Some(2) => [MFX_IMPL_HARDWARE3, MFX_IMPL_HARDWARE, MFX_IMPL_HARDWARE2, MFX_IMPL_HARDWARE4, MFX_IMPL_HARDWARE_ANY],
        Some(3) => [MFX_IMPL_HARDWARE4, MFX_IMPL_HARDWARE, MFX_IMPL_HARDWARE2, MFX_IMPL_HARDWARE3, MFX_IMPL_HARDWARE_ANY],
        _ => [MFX_IMPL_HARDWARE, MFX_IMPL_HARDWARE2, MFX_IMPL_HARDWARE3, MFX_IMPL_HARDWARE4, MFX_IMPL_HARDWARE_ANY],
    };
    for impl_base in ordered {
        let mut session: MfxSession = ptr::null_mut();
        let par = MfxInitParam {
            implementation: impl_base | MFX_IMPL_VIA_D3D11,
            version: MfxVersion { minor: 25, major: 1 },
            ..Default::default()
        };
        let sts = unsafe { init_ex(par, &mut session) };
        if sts >= MFX_ERR_NONE && !session.is_null() {
            return Ok(session);
        }
        last_sts = sts;
    }
    Err(format!("MFXInitEx failed ({last_sts})"))
}

fn build_params(
    codec_id: u32,
    crop: (u32, u32),
    aligned: (u16, u16),
    fps: u32,
    rate_control: RateControl,
    gop_seconds: u32,
    preset: EncoderPreset,
) -> MfxVideoParam {
    let mut param = MfxVideoParam {
        async_depth: ASYNC_DEPTH as u16,
        io_pattern: MFX_IOPATTERN_IN_VIDEO_MEMORY,
        ..Default::default()
    };
    let codec_profile = match codec_id {
        MFX_CODEC_HEVC => MFX_PROFILE_HEVC_MAIN,
        MFX_CODEC_AV1 => MFX_PROFILE_AV1_MAIN,
        _ => MFX_PROFILE_AVC_HIGH,
    };
    let target_usage = match preset {
        EncoderPreset::Fast => MFX_TARGETUSAGE_BEST_SPEED,
        EncoderPreset::Balanced => MFX_TARGETUSAGE_BALANCED,
        EncoderPreset::Quality => MFX_TARGETUSAGE_BEST_QUALITY,
    };
    let mut mfx = MfxInfoMfx {
        low_power: MFX_CODINGOPTION_ON,
        frame_info: MfxFrameInfo {
            fourcc: MFX_FOURCC_NV12,
            size: MfxFrameSizeUnion {
                dims: MfxFrameDims {
                    width: aligned.0,
                    height: aligned.1,
                    crop_x: 0,
                    crop_y: 0,
                    crop_w: crop.0 as u16,
                    crop_h: crop.1 as u16,
                },
            },
            frame_rate_ext_n: fps,
            frame_rate_ext_d: 1,
            aspect_ratio_w: 1,
            aspect_ratio_h: 1,
            pic_struct: MFX_PICSTRUCT_PROGRESSIVE,
            chroma_format: MFX_CHROMAFORMAT_YUV420,
            ..Default::default()
        },
        codec_id,
        codec_profile,
        target_usage,
        gop_pic_size: (fps * gop_seconds.clamp(1, 2)).min(u16::MAX as u32) as u16,
        gop_ref_dist: 1,
        num_slice: if codec_id == MFX_CODEC_AVC { 1 } else { 0 },
        idr_interval: u16::from(codec_id == MFX_CODEC_HEVC),
        ..Default::default()
    };

    match rate_control {
        RateControl::Vbr { bitrate_bps } => {
            let kbps = (bitrate_bps / 1_000).max(100);
            let max_kbps = kbps.saturating_mul(3) / 2;
            let mult = (max_kbps / u16::MAX as u32 + 1).clamp(1, u16::MAX as u32);
            let scaled_target = (kbps / mult).clamp(1, u16::MAX as u32) as u16;
            let scaled_max = (max_kbps / mult).clamp(scaled_target as u32, u16::MAX as u32) as u16;
            let buf_kb = (kbps / 8 / mult).clamp(16, u16::MAX as u32) as u16;
            mfx.brc_param_multiplier = mult as u16;
            mfx.rate_control_method = MFX_RATECONTROL_VBR;
            mfx.target_kbps_or_qpp = scaled_target;
            mfx.max_kbps_or_qpb = scaled_max;
            mfx.buffer_size_in_kb = buf_kb.saturating_mul(2);
            mfx.initial_delay_or_qpi = buf_kb;
        }
        RateControl::Cqp { qp, .. } => {
            let q = if codec_id == MFX_CODEC_AV1 {
                (((qp.clamp(1, 51) - 1) * 255) / 50).clamp(1, 255) as u16
            } else {
                qp.clamp(1, 51) as u16
            };
            mfx.rate_control_method = MFX_RATECONTROL_CQP;
            mfx.initial_delay_or_qpi = q;
            mfx.target_kbps_or_qpp = q;
            mfx.max_kbps_or_qpb = q;
        }
    }

    param.u = MfxOrVpp { mfx };
    param
}

/// Verifies QSV H.264 VDEnc end-to-end when an Intel GPU is present.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::TICKS_PER_SECOND;
    use crate::win::mf::{Converter, Media, Mp4};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_SDK_VERSION, D3D11CreateDevice,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn qsv_vdenc_encodes_16_aligned_nv12_when_intel_gpu_present() {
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
            let mut qsv = match QsvEncoder::open(
                &device,
                VideoCodec::H264,
                SIZE,
                60,
                RateControl::Vbr { bitrate_bps: 4_000_000 },
                2,
                EncoderPreset::Fast,
            ) {
                Ok(q) => q,
                Err(e) => return eprintln!("skipped, QSV VDEnc unavailable ({e})"),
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
            let converter = Converter::new(&device, &canvas, SIZE, SIZE, 8, true).unwrap();
            let textures = converter.textures();
            let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
            textures[0].GetDesc(&mut tex_desc);
            assert_eq!((tex_desc.Width, tex_desc.Height), (640, 368));
            qsv.bind_textures(&textures).unwrap();

            let step = TICKS_PER_SECOND / 60;
            let mut packets = Vec::new();
            for i in 0..10i64 {
                converter.convert(i as usize % textures.len()).unwrap();
                if i == 0 {
                    qsv.force_keyframe();
                }
                loop {
                    match qsv.next_event().unwrap() {
                        VideoEvent::NeedInput => {
                            assert!(matches!(qsv.try_next_event().unwrap(), None | Some(VideoEvent::HaveOutput)));
                            break;
                        }
                        VideoEvent::HaveOutput => packets.extend(qsv.pull().unwrap()),
                        VideoEvent::Drained | VideoEvent::Other => {}
                    }
                }
                qsv.push(i as usize % textures.len(), i * step, step).unwrap();
            }
            qsv.drain().unwrap();
            loop {
                match qsv.next_event().unwrap() {
                    VideoEvent::HaveOutput => packets.extend(qsv.pull().unwrap()),
                    VideoEvent::Drained => break,
                    _ => {}
                }
            }
            assert_eq!(packets.len(), 10);
            assert!(packets[0].key);
            let out_type = qsv.output_type().unwrap();
            let path = std::env::temp_dir().join(format!("slimframes-qsv-{}.mp4", std::process::id()));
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

    #[test]
    fn qsv_probes_h264_hevc_av1_without_panicking() {
        assert_eq!(QSV_DLL_NAMES, ["libmfx64-gen.dll", "libmfx-gen.dll", "libmfxhw64.dll"]);
        unsafe {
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
            let support = QsvEncoder::probe_adapter(&device);
            eprintln!("QSV probe support = {support:?}");
        }
    }
}
