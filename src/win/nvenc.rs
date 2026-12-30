//! Direct NVIDIA NVENC hardware encoder backed by `nvEncodeAPI64.dll`.
//! Falls back to Media Foundation whenever NVIDIA hardware or NVENC 12.0 is unavailable.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::IMFMediaType;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{GUID, Interface, PCSTR, s, w};

use super::mf::{
    CodecSupport, VideoEvent, build_av1_codec_config_from_obu, build_encoded_video_type,
    default_mpeg2_profile,
};
use crate::config::{EncoderPreset, RateControl, VideoCodec};
use crate::media::Packet;

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const ASYNC_DEPTH: usize = 4;
const NV_MAX_SEQ_HDR_LEN: usize = 512;

static ACTIVE_NVENC_SESSIONS: AtomicUsize = AtomicUsize::new(0);

const NVENCAPI_MIN_MAX_VERSION: u32 = 12 << 4;
const NVENCAPI_VERSION_12_0: u32 = 12;

const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = 0x7002_000C;
const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = 0x7001_000C;
const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = 0x7001_000C;
const NV_ENC_RC_PARAMS_VER: u32 = 0x7001_000C;
const NV_ENC_PRESET_CONFIG_VER: u32 = 0xF004_000C;
const NV_ENC_CONFIG_VER: u32 = 0xF008_000C;
const NV_ENC_INITIALIZE_PARAMS_VER: u32 = 0xF005_000C;
const NV_ENC_REGISTER_RESOURCE_VER: u32 = 0x7004_000C;
const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = 0x7004_000C;
const NV_ENC_PIC_PARAMS_VER: u32 = 0xF006_000C;
const NV_ENC_LOCK_BITSTREAM_VER: u32 = 0x7002_000C;
const NV_ENC_SEQUENCE_PARAM_PAYLOAD_VER: u32 = 0x7001_000C;
const NV_ENC_EVENT_PARAMS_VER: u32 = 0x7001_000C;

const NV_ENC_SUCCESS: u32 = 0;
const NV_ENC_ERR_LOCK_BUSY: u32 = 13;
const NV_ENC_ERR_NEED_MORE_INPUT: u32 = 17;
const NV_ENC_ERR_ENCODER_BUSY: u32 = 18;

const NV_ENC_DEVICE_TYPE_DIRECTX: u32 = 0;
const NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX: u32 = 0;
const NV_ENC_BUFFER_FORMAT_NV12: u32 = 0x0000_0001;
const NV_ENC_INPUT_IMAGE: u32 = 0;

const NV_ENC_TUNING_INFO_LOW_LATENCY: u32 = 2;
const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: u32 = 3;

const NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME: u32 = 1;
const NV_ENC_PARAMS_RC_CONSTQP: u32 = 0;
const NV_ENC_PARAMS_RC_VBR: u32 = 1;

const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 0x2;
const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
const NV_ENC_PIC_FLAG_EOS: u32 = 0x8;

const NV_ENC_PIC_STRUCT_FRAME: u32 = 0x01;
const NV_ENC_PIC_TYPE_I: u32 = 0x02;
const NV_ENC_PIC_TYPE_IDR: u32 = 0x03;

const NV_ENC_CODEC_H264_GUID: GUID = GUID::from_u128(0x6bc82762_4e63_4ca4_aa85_1e50f321f6bf);
const NV_ENC_CODEC_HEVC_GUID: GUID = GUID::from_u128(0x790cdc88_4522_4d7b_9425_bda9975f7603);
const NV_ENC_CODEC_AV1_GUID: GUID = GUID::from_u128(0x0a352289_0aa7_4759_862d_5d15cd16d254);

const NV_ENC_H264_PROFILE_HIGH_GUID: GUID = GUID::from_u128(0xe7cbc309_4f7a_4b89_af2a_d537c92be310);
const NV_ENC_HEVC_PROFILE_MAIN_GUID: GUID = GUID::from_u128(0xb514c39a_b55b_40fa_878f_f1253b4dfdec);
const NV_ENC_AV1_PROFILE_MAIN_GUID: GUID = GUID::from_u128(0x5f2a39f5_f14e_4f95_9a9e_b76d568fcf97);

const NV_ENC_PRESET_P2_GUID: GUID = GUID::from_u128(0xf581cfb8_88d6_4381_93f0_df13f9c27dab);
const NV_ENC_PRESET_P4_GUID: GUID = GUID::from_u128(0x90a7b826_df06_4862_b9d2_cd6d73a08681);
const NV_ENC_PRESET_P6_GUID: GUID = GUID::from_u128(0x8e75c279_6299_4ab6_8302_0b215a335cf5);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvEncQp {
    qp_inter_p: u32,
    qp_inter_b: u32,
    qp_intra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncRcParams {
    version: u32,
    rate_control_mode: u32,
    const_qp: NvEncQp,
    average_bit_rate: u32,
    max_bit_rate: u32,
    vbv_buffer_size: u32,
    vbv_initial_delay: u32,
    flags: u32,
    min_qp: NvEncQp,
    max_qp: NvEncQp,
    initial_rc_qp: NvEncQp,
    temporal_layer_idx_mask: u32,
    temporal_layer_qp: [u8; 8],
    target_quality: u8,
    target_quality_lsb: u8,
    lookahead_depth: u16,
    low_delay_key_frame_scale: u8,
    y_dc_qp_index_offset: i8,
    u_dc_qp_index_offset: i8,
    v_dc_qp_index_offset: i8,
    qp_map_mode: u32,
    multi_pass: u32,
    alpha_layer_bitrate_ratio: u32,
    cb_qp_index_offset: i8,
    cr_qp_index_offset: i8,
    reserved2: u16,
    reserved: [u32; 4],
}

impl Default for NvEncRcParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvEncVuiParameters {
    overscan_info_present_flag: u32,
    overscan_info: u32,
    video_signal_type_present_flag: u32,
    video_format: u32,
    video_full_range_flag: u32,
    colour_description_present_flag: u32,
    colour_primaries: u32,
    transfer_characteristics: u32,
    colour_matrix: u32,
    chroma_sample_location_flag: u32,
    chroma_sample_location_top: u32,
    chroma_sample_location_bot: u32,
    bitstream_restriction_flag: u32,
    timing_info_present_flag: u32,
    num_unit_in_ticks: u32,
    time_scale: u32,
    reserved: [u32; 12],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncConfigH264 {
    flags: u32,
    level: u32,
    idr_period: u32,
    separate_colour_plane_flag: u32,
    disable_deblocking_filter_idc: u32,
    num_temporal_layers: u32,
    sps_id: u32,
    pps_id: u32,
    adaptive_transform_mode: u32,
    fmo_mode: u32,
    bdirect_mode: u32,
    entropy_coding_mode: u32,
    stereo_mode: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames: u32,
    slice_mode: u32,
    slice_mode_data: u32,
    h264_vui_parameters: NvEncVuiParameters,
    ltr_num_frames: u32,
    ltr_trust_mode: u32,
    chroma_format_idc: u32,
    max_temporal_layers: u32,
    use_bframes_as_ref: u32,
    num_ref_l0: u32,
    num_ref_l1: u32,
    reserved1: [u32; 267],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncConfigHevc {
    level: u32,
    tier: u32,
    min_cu_size: u32,
    max_cu_size: u32,
    flags: u32,
    idr_period: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames_in_dpb: u32,
    ltr_num_frames: u32,
    vps_id: u32,
    sps_id: u32,
    pps_id: u32,
    slice_mode: u32,
    slice_mode_data: u32,
    max_temporal_layers_minus1: u32,
    hevc_vui_parameters: NvEncVuiParameters,
    ltr_trust_mode: u32,
    use_bframes_as_ref: u32,
    num_ref_l0: u32,
    num_ref_l1: u32,
    reserved1: [u32; 214],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncConfigAv1 {
    level: u32,
    tier: u32,
    min_part_size: u32,
    max_part_size: u32,
    flags: u32,
    idr_period: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames_in_dpb: u32,
    num_tile_columns: u32,
    num_tile_rows: u32,
    tile_widths: *mut u32,
    tile_heights: *mut u32,
    max_temporal_layers_minus1: u32,
    color_primaries: u32,
    transfer_characteristics: u32,
    matrix_coefficients: u32,
    color_range: u32,
    chroma_sample_position: u32,
    use_bframes_as_ref: u32,
    film_grain_params: *mut c_void,
    num_fwd_refs: u32,
    num_bwd_refs: u32,
    reserved1: [u32; 235],
    reserved2: [*mut c_void; 62],
}

#[repr(C)]
#[derive(Clone, Copy)]
union NvEncCodecConfig {
    h264: NvEncConfigH264,
    hevc: NvEncConfigHevc,
    av1: NvEncConfigAv1,
    raw: [u32; 448],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncConfig {
    version: u32,
    profile_guid: GUID,
    gop_length: u32,
    frame_interval_p: i32,
    mono_chrome_encoding: u32,
    frame_field_mode: u32,
    mv_precision: u32,
    rc_params: NvEncRcParams,
    encode_codec_config: NvEncCodecConfig,
    reserved: [u32; 278],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncConfig {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncPresetConfig {
    version: u32,
    preset_cfg: NvEncConfig,
    reserved1: [u32; 255],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncPresetConfig {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncInitializeParams {
    version: u32,
    encode_guid: GUID,
    preset_guid: GUID,
    encode_width: u32,
    encode_height: u32,
    dar_width: u32,
    dar_height: u32,
    frame_rate_num: u32,
    frame_rate_den: u32,
    enable_encode_async: u32,
    enable_ptd: u32,
    flags: u32,
    priv_data_size: u32,
    priv_data: *mut c_void,
    encode_config: *mut NvEncConfig,
    max_encode_width: u32,
    max_encode_height: u32,
    max_me_hint_counts_per_block: [[u32; 4]; 2],
    tuning_info: u32,
    buffer_format: u32,
    reserved: [u32; 287],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncInitializeParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncOpenEncodeSessionExParams {
    version: u32,
    device_type: u32,
    device: *mut c_void,
    reserved: *mut c_void,
    api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncOpenEncodeSessionExParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncCreateBitstreamBuffer {
    version: u32,
    size: u32,
    memory_heap: u32,
    reserved: u32,
    bitstream_buffer: *mut c_void,
    bitstream_buffer_ptr: *mut c_void,
    reserved1: [u32; 58],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncCreateBitstreamBuffer {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncRegisterResource {
    version: u32,
    resource_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    sub_resource_index: u32,
    resource_to_register: *mut c_void,
    registered_resource: *mut c_void,
    buffer_format: u32,
    buffer_usage: u32,
    p_input_fence_point: *mut c_void,
    reserved1: [u32; 247],
    reserved2: [*mut c_void; 61],
}

impl Default for NvEncRegisterResource {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncMapInputResource {
    version: u32,
    sub_resource_index: u32,
    input_resource: *mut c_void,
    registered_resource: *mut c_void,
    mapped_resource: *mut c_void,
    mapped_buffer_fmt: u32,
    reserved1: [u32; 251],
    reserved2: [*mut c_void; 63],
}

impl Default for NvEncMapInputResource {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncPicParams {
    version: u32,
    input_width: u32,
    input_height: u32,
    input_pitch: u32,
    encode_pic_flags: u32,
    frame_idx: u32,
    input_time_stamp: u64,
    input_duration: u64,
    input_buffer: *mut c_void,
    output_bitstream: *mut c_void,
    completion_event: *mut c_void,
    buffer_fmt: u32,
    picture_struct: u32,
    picture_type: u32,
    codec_pic_params: [u64; 194],
    me_hint_counts_per_block: [[u32; 4]; 2],
    me_external_hints: *mut c_void,
    reserved1: [u32; 6],
    reserved2: [*mut c_void; 2],
    qp_delta_map: *mut i8,
    qp_delta_map_size: u32,
    reserved_bit_fields: u32,
    me_hint_ref_pic_dist: [u16; 2],
    alpha_buffer: *mut c_void,
    me_external_sb_hints: *mut c_void,
    me_sb_hints_count: u32,
    reserved3: [u32; 285],
    reserved4: [*mut c_void; 58],
}

impl Default for NvEncPicParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncLockBitstream {
    version: u32,
    flags: u32,
    output_bitstream: *mut c_void,
    slice_offsets: *mut u32,
    frame_idx: u32,
    hw_encode_status: u32,
    num_slices: u32,
    bitstream_size_in_bytes: u32,
    output_time_stamp: u64,
    output_duration: u64,
    bitstream_buffer_ptr: *mut c_void,
    picture_type: u32,
    picture_struct: u32,
    frame_avg_qp: u32,
    frame_satd: u32,
    ltr_frame_idx: u32,
    ltr_frame_bitmap: u32,
    temporal_id: u32,
    reserved: [u32; 12],
    intra_mb_count: u32,
    inter_mb_count: u32,
    average_mvx: i32,
    average_mvy: i32,
    alpha_layer_size_in_bytes: u32,
    reserved1: [u32; 218],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncLockBitstream {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncSequenceParamPayload {
    version: u32,
    in_buffer_size: u32,
    sps_id: u32,
    pps_id: u32,
    spspps_buffer: *mut c_void,
    out_spspps_payload_size: *mut u32,
    reserved: [u32; 250],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncSequenceParamPayload {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncEventParams {
    version: u32,
    reserved: u32,
    completion_event: *mut c_void,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncEventParams {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

type FnNvEncGetEncodeGuidCount = unsafe extern "system" fn(*mut c_void, *mut u32) -> u32;
type FnNvEncGetEncodeGuids = unsafe extern "system" fn(*mut c_void, *mut GUID, u32, *mut u32) -> u32;
type FnNvEncInitializeEncoder = unsafe extern "system" fn(*mut c_void, *mut NvEncInitializeParams) -> u32;
type FnNvEncCreateBitstreamBuffer = unsafe extern "system" fn(*mut c_void, *mut NvEncCreateBitstreamBuffer) -> u32;
type FnNvEncDestroyBitstreamBuffer = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type FnNvEncEncodePicture = unsafe extern "system" fn(*mut c_void, *mut NvEncPicParams) -> u32;
type FnNvEncLockBitstream = unsafe extern "system" fn(*mut c_void, *mut NvEncLockBitstream) -> u32;
type FnNvEncUnlockBitstream = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type FnNvEncGetSequenceParams = unsafe extern "system" fn(*mut c_void, *mut NvEncSequenceParamPayload) -> u32;
type FnNvEncRegisterAsyncEvent = unsafe extern "system" fn(*mut c_void, *mut NvEncEventParams) -> u32;
type FnNvEncUnregisterAsyncEvent = unsafe extern "system" fn(*mut c_void, *mut NvEncEventParams) -> u32;
type FnNvEncMapInputResource = unsafe extern "system" fn(*mut c_void, *mut NvEncMapInputResource) -> u32;
type FnNvEncUnmapInputResource = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type FnNvEncDestroyEncoder = unsafe extern "system" fn(*mut c_void) -> u32;
type FnNvEncOpenEncodeSessionEx = unsafe extern "system" fn(*mut NvEncOpenEncodeSessionExParams, *mut *mut c_void) -> u32;
type FnNvEncRegisterResource = unsafe extern "system" fn(*mut c_void, *mut NvEncRegisterResource) -> u32;
type FnNvEncUnregisterResource = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type FnNvEncGetLastErrorString = unsafe extern "system" fn(*mut c_void) -> *const std::ffi::c_char;
type FnNvEncGetEncodePresetConfigEx =
    unsafe extern "system" fn(*mut c_void, GUID, GUID, u32, *mut NvEncPresetConfig) -> u32;

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncodeApiFunctionList {
    version: u32,
    reserved: u32,
    nv_enc_open_encode_session: *mut c_void,
    nv_enc_get_encode_guid_count: Option<FnNvEncGetEncodeGuidCount>,
    nv_enc_get_encode_profile_guid_count: *mut c_void,
    nv_enc_get_encode_profile_guids: *mut c_void,
    nv_enc_get_encode_guids: Option<FnNvEncGetEncodeGuids>,
    nv_enc_get_input_format_count: *mut c_void,
    nv_enc_get_input_formats: *mut c_void,
    nv_enc_get_encode_caps: *mut c_void,
    nv_enc_get_encode_preset_count: *mut c_void,
    nv_enc_get_encode_preset_guids: *mut c_void,
    nv_enc_get_encode_preset_config: *mut c_void,
    nv_enc_initialize_encoder: Option<FnNvEncInitializeEncoder>,
    nv_enc_create_input_buffer: *mut c_void,
    nv_enc_destroy_input_buffer: *mut c_void,
    nv_enc_create_bitstream_buffer: Option<FnNvEncCreateBitstreamBuffer>,
    nv_enc_destroy_bitstream_buffer: Option<FnNvEncDestroyBitstreamBuffer>,
    nv_enc_encode_picture: Option<FnNvEncEncodePicture>,
    nv_enc_lock_bitstream: Option<FnNvEncLockBitstream>,
    nv_enc_unlock_bitstream: Option<FnNvEncUnlockBitstream>,
    nv_enc_lock_input_buffer: *mut c_void,
    nv_enc_unlock_input_buffer: *mut c_void,
    nv_enc_get_encode_stats: *mut c_void,
    nv_enc_get_sequence_params: Option<FnNvEncGetSequenceParams>,
    nv_enc_register_async_event: Option<FnNvEncRegisterAsyncEvent>,
    nv_enc_unregister_async_event: Option<FnNvEncUnregisterAsyncEvent>,
    nv_enc_map_input_resource: Option<FnNvEncMapInputResource>,
    nv_enc_unmap_input_resource: Option<FnNvEncUnmapInputResource>,
    nv_enc_destroy_encoder: Option<FnNvEncDestroyEncoder>,
    nv_enc_invalidate_ref_frames: *mut c_void,
    nv_enc_open_encode_session_ex: Option<FnNvEncOpenEncodeSessionEx>,
    nv_enc_register_resource: Option<FnNvEncRegisterResource>,
    nv_enc_unregister_resource: Option<FnNvEncUnregisterResource>,
    nv_enc_reconfigure_encoder: *mut c_void,
    reserved1: *mut c_void,
    nv_enc_create_mv_buffer: *mut c_void,
    nv_enc_destroy_mv_buffer: *mut c_void,
    nv_enc_run_motion_estimation_only: *mut c_void,
    nv_enc_get_last_error_string: Option<FnNvEncGetLastErrorString>,
    nv_enc_set_io_cuda_streams: *mut c_void,
    nv_enc_get_encode_preset_config_ex: Option<FnNvEncGetEncodePresetConfigEx>,
    nv_enc_get_sequence_param_ex: *mut c_void,
    reserved2: [*mut c_void; 277],
}

impl Default for NvEncodeApiFunctionList {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

const _: () = {
    assert!(size_of::<NvEncodeApiFunctionList>() == 2552);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_guid_count) == 16);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_guids) == 40);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_initialize_encoder) == 96);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_create_bitstream_buffer) == 120);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_bitstream_buffer) == 128);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_encode_picture) == 136);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_lock_bitstream) == 144);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_unlock_bitstream) == 152);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_sequence_params) == 184);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_register_async_event) == 192);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_unregister_async_event) == 200);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_map_input_resource) == 208);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_unmap_input_resource) == 216);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_encoder) == 224);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_open_encode_session_ex) == 240);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_register_resource) == 248);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_unregister_resource) == 256);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_last_error_string) == 304);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_preset_config_ex) == 320);

    assert!(size_of::<NvEncOpenEncodeSessionExParams>() == 1552);
    assert!(offset_of!(NvEncOpenEncodeSessionExParams, device) == 8);
    assert!(offset_of!(NvEncOpenEncodeSessionExParams, api_version) == 24);

    assert!(size_of::<NvEncCreateBitstreamBuffer>() == 776);
    assert!(offset_of!(NvEncCreateBitstreamBuffer, bitstream_buffer) == 16);

    assert!(size_of::<NvEncRcParams>() == 128);
    assert!(offset_of!(NvEncRcParams, const_qp) == 8);
    assert!(offset_of!(NvEncRcParams, average_bit_rate) == 20);
    assert!(offset_of!(NvEncRcParams, min_qp) == 40);
    assert!(offset_of!(NvEncRcParams, target_quality) == 88);

    assert!(size_of::<NvEncVuiParameters>() == 112);
    assert!(size_of::<NvEncConfigH264>() == 1792);
    assert!(offset_of!(NvEncConfigH264, idr_period) == 8);
    assert!(offset_of!(NvEncConfigH264, h264_vui_parameters) == 72);
    assert!(offset_of!(NvEncConfigH264, chroma_format_idc) == 192);

    assert!(size_of::<NvEncConfigHevc>() == 1560);
    assert!(offset_of!(NvEncConfigHevc, idr_period) == 20);
    assert!(offset_of!(NvEncConfigHevc, hevc_vui_parameters) == 64);

    assert!(size_of::<NvEncConfigAv1>() == 1552);
    assert!(offset_of!(NvEncConfigAv1, idr_period) == 20);
    assert!(offset_of!(NvEncConfigAv1, tile_widths) == 48);
    assert!(offset_of!(NvEncConfigAv1, color_primaries) == 68);
    assert!(offset_of!(NvEncConfigAv1, chroma_sample_position) == 84);

    assert!(size_of::<NvEncCodecConfig>() == 1792);
    assert!(size_of::<NvEncConfig>() == 3584);
    assert!(offset_of!(NvEncConfig, profile_guid) == 4);
    assert!(offset_of!(NvEncConfig, gop_length) == 20);
    assert!(offset_of!(NvEncConfig, frame_interval_p) == 24);
    assert!(offset_of!(NvEncConfig, rc_params) == 40);
    assert!(offset_of!(NvEncConfig, encode_codec_config) == 168);

    assert!(size_of::<NvEncPresetConfig>() == 5128);
    assert!(offset_of!(NvEncPresetConfig, preset_cfg) == 8);

    assert!(size_of::<NvEncInitializeParams>() == 1808);
    assert!(offset_of!(NvEncInitializeParams, encode_guid) == 4);
    assert!(offset_of!(NvEncInitializeParams, encode_width) == 36);
    assert!(offset_of!(NvEncInitializeParams, encode_config) == 88);
    assert!(offset_of!(NvEncInitializeParams, tuning_info) == 136);

    assert!(size_of::<NvEncRegisterResource>() == 1536);
    assert!(offset_of!(NvEncRegisterResource, resource_to_register) == 24);
    assert!(offset_of!(NvEncRegisterResource, registered_resource) == 32);
    assert!(offset_of!(NvEncRegisterResource, buffer_format) == 40);

    assert!(size_of::<NvEncMapInputResource>() == 1544);
    assert!(offset_of!(NvEncMapInputResource, registered_resource) == 16);
    assert!(offset_of!(NvEncMapInputResource, mapped_resource) == 24);
    assert!(offset_of!(NvEncMapInputResource, mapped_buffer_fmt) == 32);

    assert!(size_of::<NvEncPicParams>() == 3360);
    assert!(offset_of!(NvEncPicParams, input_time_stamp) == 24);
    assert!(offset_of!(NvEncPicParams, input_buffer) == 40);
    assert!(offset_of!(NvEncPicParams, output_bitstream) == 48);
    assert!(offset_of!(NvEncPicParams, completion_event) == 56);
    assert!(offset_of!(NvEncPicParams, picture_type) == 72);
    assert!(offset_of!(NvEncPicParams, codec_pic_params) == 80);

    assert!(size_of::<NvEncLockBitstream>() == 1544);
    assert!(offset_of!(NvEncLockBitstream, output_bitstream) == 8);
    assert!(offset_of!(NvEncLockBitstream, bitstream_size_in_bytes) == 36);
    assert!(offset_of!(NvEncLockBitstream, bitstream_buffer_ptr) == 56);
    assert!(offset_of!(NvEncLockBitstream, picture_type) == 64);

    assert!(size_of::<NvEncSequenceParamPayload>() == 1544);
    assert!(offset_of!(NvEncSequenceParamPayload, spspps_buffer) == 16);
    assert!(offset_of!(NvEncSequenceParamPayload, out_spspps_payload_size) == 24);

    assert!(size_of::<NvEncEventParams>() == 1544);
    assert!(offset_of!(NvEncEventParams, completion_event) == 8);
};

type FnNvEncodeApiGetMaxSupportedVersion = unsafe extern "system" fn(*mut u32) -> u32;
type FnNvEncodeApiCreateInstance = unsafe extern "system" fn(*mut NvEncodeApiFunctionList) -> u32;

struct NvencApi {
    module: HMODULE,
    fn_list: NvEncodeApiFunctionList,
}

impl Drop for NvencApi {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            let _ = unsafe { FreeLibrary(self.module) };
        }
    }
}

impl NvencApi {
    fn load() -> Result<Self, String> {
        let module = unsafe { LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .or_else(|_| unsafe { LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) })
            .map_err(|e| format!("nvEncodeAPI64.dll unavailable ({e})"))?;

        let load_res = (|| -> Result<NvEncodeApiFunctionList, String> {
            let sym = |name: PCSTR| -> Result<NonNull<c_void>, String> {
                let addr = unsafe { GetProcAddress(module, name) }
                    .ok_or_else(|| "missing NVENC entry point in nvEncodeAPI64.dll".to_owned())?;
                Ok(NonNull::new(addr as *mut c_void).expect("GetProcAddress returned null"))
            };
            let get_max: FnNvEncodeApiGetMaxSupportedVersion =
                unsafe { std::mem::transmute(sym(s!("NvEncodeAPIGetMaxSupportedVersion"))?.as_ptr()) };
            let create_inst: FnNvEncodeApiCreateInstance =
                unsafe { std::mem::transmute(sym(s!("NvEncodeAPICreateInstance"))?.as_ptr()) };

            let mut max_ver = 0u32;
            let sts = unsafe { get_max(&mut max_ver) };
            if sts != NV_ENC_SUCCESS {
                return Err(format!("NvEncodeAPIGetMaxSupportedVersion failed ({sts})"));
            }
            if max_ver < NVENCAPI_MIN_MAX_VERSION {
                return Err(format!(
                    "NVENC driver API {}.{} older than required 12.0",
                    max_ver >> 4,
                    max_ver & 0x0F
                ));
            }

            let mut fn_list = NvEncodeApiFunctionList {
                version: NV_ENCODE_API_FUNCTION_LIST_VER,
                ..Default::default()
            };
            let sts = unsafe { create_inst(&mut fn_list) };
            if sts != NV_ENC_SUCCESS {
                return Err(format!("NvEncodeAPICreateInstance failed ({sts})"));
            }
            Ok(fn_list)
        })();

        match load_res {
            Ok(fn_list) => Ok(Self { module, fn_list }),
            Err(e) => {
                let _ = unsafe { FreeLibrary(module) };
                Err(e)
            }
        }
    }

    fn last_error(&self, encoder: *mut c_void) -> Option<String> {
        let f = self.fn_list.nv_enc_get_last_error_string?;
        let ptr = unsafe { f(encoder) };
        if ptr.is_null() {
            return None;
        }
        let text = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy().trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    fn err(&self, encoder: *mut c_void, op: &str, sts: u32) -> String {
        match self.last_error(encoder) {
            Some(detail) => format!("{op} failed ({sts}, {detail})"),
            None => format!("{op} failed ({sts})"),
        }
    }
}

/// Ref-counted mapping state per D3D11 NV12 ring slot so CFR/keepalive duplicate `last_slot`
/// submissions never invoke `nvEncMapInputResource` concurrently on an already-mapped resource.
#[derive(Default)]
struct SlotMapState {
    registered: Vec<*mut c_void>,
    mapped_ptr: Vec<*mut c_void>,
    map_count: Vec<u32>,
}

impl SlotMapState {
    fn reset(&mut self, registered: Vec<*mut c_void>) {
        let n = registered.len();
        self.registered = registered;
        self.mapped_ptr = vec![ptr::null_mut(); n];
        self.map_count = vec![0; n];
    }

    fn acquire_mapped(
        &mut self,
        slot: usize,
        mut map_fn: impl FnMut(*mut c_void) -> Result<*mut c_void, String>,
    ) -> Result<*mut c_void, String> {
        let reg = *self.registered.get(slot).ok_or("NVENC input slot out of range")?;
        if self.map_count[slot] == 0 {
            let mapped = map_fn(reg)?;
            self.mapped_ptr[slot] = mapped;
        }
        self.map_count[slot] += 1;
        Ok(self.mapped_ptr[slot])
    }

    fn release_mapped(
        &mut self,
        slot: usize,
        mut unmap_fn: impl FnMut(*mut c_void),
    ) {
        let Some(count) = self.map_count.get_mut(slot) else { return };
        if *count == 0 {
            return;
        }
        *count -= 1;
        if *count == 0 {
            let mapped = std::mem::replace(&mut self.mapped_ptr[slot], ptr::null_mut());
            if !mapped.is_null() {
                unmap_fn(mapped);
            }
        }
    }
}

struct NvencTask {
    bitstream: *mut c_void,
    event: Option<HANDLE>,
}

#[derive(Clone, Copy)]
struct PendingFrame {
    task_idx: usize,
    slot: usize,
    pts: i64,
    duration: i64,
    ready: bool,
}

pub struct NvencEncoder {
    api: NvencApi,
    encoder: *mut c_void,
    slots: SlotMapState,
    tasks: Vec<NvencTask>,
    free_tasks: VecDeque<usize>,
    pending: VecDeque<PendingFrame>,
    async_enabled: bool,
    eos_event: Option<HANDLE>,
    input_ready_emitted: bool,
    draining: bool,
    drain_sent: bool,
    force_keyframe: bool,
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    nominal_bitrate: u32,
    output_media_type: Option<IMFMediaType>,
    pub name: String,
    _device: ID3D11Device,
}

unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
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
        if desc.VendorId != NVIDIA_VENDOR_ID {
            return Err("not an NVIDIA GPU".into());
        }

        let api = NvencApi::load()?;
        let encoder = open_session(&api, device)?;
        ACTIVE_NVENC_SESSIONS.fetch_add(1, Ordering::AcqRel);
        let mut enc = Self {
            api,
            encoder,
            slots: SlotMapState::default(),
            tasks: Vec::new(),
            free_tasks: VecDeque::new(),
            pending: VecDeque::new(),
            async_enabled: false,
            eos_event: None,
            input_ready_emitted: false,
            draining: false,
            drain_sent: false,
            force_keyframe: false,
            codec,
            size,
            fps,
            nominal_bitrate: match rate_control {
                RateControl::Vbr { bitrate_bps } => bitrate_bps,
                RateControl::Cqp { nominal_bitrate_bps, .. } => nominal_bitrate_bps,
            },
            output_media_type: None,
            name: format!("NVIDIA NVENC ({})", preset.label()),
            _device: device.clone(),
        };

        let codec_guid = codec_guid(codec);
        let supported = supported_encode_guids(&enc.api, enc.encoder)?;
        if !supported.contains(&codec_guid) {
            return Err(format!("NVENC does not support {} on this GPU", codec.label()));
        }

        let (preset_guid, tuning_info) = match preset {
            EncoderPreset::Fast => (NV_ENC_PRESET_P2_GUID, NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY),
            EncoderPreset::Balanced => (NV_ENC_PRESET_P4_GUID, NV_ENC_TUNING_INFO_LOW_LATENCY),
            EncoderPreset::Quality => (NV_ENC_PRESET_P6_GUID, NV_ENC_TUNING_INFO_LOW_LATENCY),
        };

        let get_preset = enc
            .api
            .fn_list
            .nv_enc_get_encode_preset_config_ex
            .ok_or("missing nvEncGetEncodePresetConfigEx")?;
        let mut preset_cfg = NvEncPresetConfig {
            version: NV_ENC_PRESET_CONFIG_VER,
            ..Default::default()
        };
        preset_cfg.preset_cfg.version = NV_ENC_CONFIG_VER;
        let sts = unsafe { get_preset(enc.encoder, codec_guid, preset_guid, tuning_info, &mut preset_cfg) };
        if sts != NV_ENC_SUCCESS {
            return Err(enc.api.err(enc.encoder, "nvEncGetEncodePresetConfigEx", sts));
        }

        let mut config = preset_cfg.preset_cfg;
        config.version = NV_ENC_CONFIG_VER;
        let gop_frames = fps.max(1) * gop_seconds.clamp(1, 2);
        configure_codec_and_rc(&mut config, codec, gop_frames, rate_control);

        let mut async_enabled = true;
        let mut init_params = NvEncInitializeParams {
            version: NV_ENC_INITIALIZE_PARAMS_VER,
            encode_guid: codec_guid,
            preset_guid,
            encode_width: size.0,
            encode_height: size.1,
            dar_width: size.0,
            dar_height: size.1,
            frame_rate_num: fps.max(1),
            frame_rate_den: 1,
            enable_encode_async: 1,
            enable_ptd: 1,
            encode_config: &raw mut config,
            tuning_info,
            ..Default::default()
        };

        let init_fn = enc.api.fn_list.nv_enc_initialize_encoder.ok_or("missing nvEncInitializeEncoder")?;
        let mut sts = unsafe { init_fn(enc.encoder, &mut init_params) };
        if sts != NV_ENC_SUCCESS {
            // Retry synchronously when async event mode is rejected on a hybrid or restricted driver.
            async_enabled = false;
            init_params.enable_encode_async = 0;
            sts = unsafe { init_fn(enc.encoder, &mut init_params) };
            if sts != NV_ENC_SUCCESS {
                return Err(enc.api.err(enc.encoder, "nvEncInitializeEncoder", sts));
            }
        }
        enc.async_enabled = async_enabled;

        let create_bs = enc
            .api
            .fn_list
            .nv_enc_create_bitstream_buffer
            .ok_or("missing nvEncCreateBitstreamBuffer")?;
        let reg_ev = enc.api.fn_list.nv_enc_register_async_event;

        for i in 0..ASYNC_DEPTH {
            let mut bs_req = NvEncCreateBitstreamBuffer {
                version: NV_ENC_CREATE_BITSTREAM_BUFFER_VER,
                ..Default::default()
            };
            let sts = unsafe { create_bs(enc.encoder, &mut bs_req) };
            if sts != NV_ENC_SUCCESS || bs_req.bitstream_buffer.is_null() {
                return Err(enc.api.err(enc.encoder, "nvEncCreateBitstreamBuffer", sts));
            }
            let event = if enc.async_enabled {
                // Manual-reset so polling in next_event()/try_next_event() never consumes the signal before pull().
                let ev = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| e.to_string())?;
                let mut ev_req = NvEncEventParams {
                    version: NV_ENC_EVENT_PARAMS_VER,
                    completion_event: ev.0,
                    ..Default::default()
                };
                if let Some(reg) = reg_ev {
                    let ests = unsafe { reg(enc.encoder, &mut ev_req) };
                    if ests != NV_ENC_SUCCESS {
                        let _ = unsafe { CloseHandle(ev) };
                        return Err(enc.api.err(enc.encoder, "nvEncRegisterAsyncEvent", ests));
                    }
                }
                Some(ev)
            } else {
                None
            };
            enc.tasks.push(NvencTask { bitstream: bs_req.bitstream_buffer, event });
            enc.free_tasks.push_back(i);
        }
        if async_enabled {
            let ev = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| e.to_string())?;
            let mut ev_req = NvEncEventParams {
                version: NV_ENC_EVENT_PARAMS_VER,
                completion_event: ev.0,
                ..Default::default()
            };
            if let Some(reg) = reg_ev {
                let ests = unsafe { reg(enc.encoder, &mut ev_req) };
                if ests != NV_ENC_SUCCESS {
                    let _ = unsafe { CloseHandle(ev) };
                    return Err(enc.api.err(enc.encoder, "nvEncRegisterAsyncEvent(EOS)", ests));
                }
            }
            enc.eos_event = Some(ev);
        }

        if let Some(seq) = fetch_sequence_params(&enc.api, enc.encoder) {
            let blob = match codec {
                VideoCodec::AV1 => build_av1_codec_config_from_obu(&seq).unwrap_or_default(),
                VideoCodec::H264 | VideoCodec::HEVC => seq,
            };
            if !blob.is_empty() || codec != VideoCodec::AV1 {
                enc.output_media_type = Some(
                    build_encoded_video_type(
                        codec,
                        size,
                        fps,
                        enc.nominal_bitrate,
                        Some(default_mpeg2_profile(codec)),
                        &blob,
                    )
                    .map_err(|e| e.to_string())?,
                );
            }
        }

        Ok(enc)
    }

    pub fn bind_textures(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), String> {
        self.unregister_all_inputs();
        if textures.is_empty() {
            return Err("no NV12 textures to bind".into());
        }
        let reg_fn = self.api.fn_list.nv_enc_register_resource.ok_or("missing nvEncRegisterResource")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { textures[0].GetDesc(&mut desc) };

        let mut registered = Vec::with_capacity(textures.len());
        for tex in textures {
            let mut req = NvEncRegisterResource {
                version: NV_ENC_REGISTER_RESOURCE_VER,
                resource_type: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
                width: desc.Width,
                height: desc.Height,
                pitch: 0,
                sub_resource_index: 0,
                resource_to_register: tex.as_raw(),
                buffer_format: NV_ENC_BUFFER_FORMAT_NV12,
                buffer_usage: NV_ENC_INPUT_IMAGE,
                ..Default::default()
            };
            let sts = unsafe { reg_fn(self.encoder, &mut req) };
            if sts != NV_ENC_SUCCESS || req.registered_resource.is_null() {
                for ptr in registered {
                    if let Some(unreg) = self.api.fn_list.nv_enc_unregister_resource {
                        let _ = unsafe { unreg(self.encoder, ptr) };
                    }
                }
                return Err(self.api.err(self.encoder, "nvEncRegisterResource", sts));
            }
            registered.push(req.registered_resource);
        }
        self.slots.reset(registered);
        Ok(())
    }

    pub fn next_event(&mut self) -> Result<VideoEvent, String> {
        if self.draining {
            if !self.drain_sent {
                self.send_eos()?;
            }
            if self.pending.is_empty() {
                return Ok(VideoEvent::Drained);
            }
            self.wait_front(5_000)?;
            return Ok(VideoEvent::HaveOutput);
        }

        if self.front_ready() {
            return Ok(VideoEvent::HaveOutput);
        }
        if !self.free_tasks.is_empty() {
            self.input_ready_emitted = true;
            return Ok(VideoEvent::NeedInput);
        }
        if self.pending.is_empty() {
            self.input_ready_emitted = true;
            return Ok(VideoEvent::NeedInput);
        }
        self.wait_front(5_000)?;
        Ok(VideoEvent::HaveOutput)
    }

    pub fn try_next_event(&mut self) -> Result<Option<VideoEvent>, String> {
        if self.draining && !self.drain_sent {
            self.send_eos()?;
        }
        if self.front_ready() {
            return Ok(Some(VideoEvent::HaveOutput));
        }
        if self.draining && self.pending.is_empty() {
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
        let task_idx = self.free_tasks.pop_front().ok_or("NVENC task pool exhausted")?;

        if let Some(ev) = self.tasks[task_idx].event
            && let Err(e) = unsafe { ResetEvent(ev) }
        {
            self.free_tasks.push_back(task_idx);
            return Err(format!("ResetEvent failed ({e})"));
        }

        let map_fn = self.api.fn_list.nv_enc_map_input_resource.ok_or("missing nvEncMapInputResource")?;
        let unmap_fn = self.api.fn_list.nv_enc_unmap_input_resource;
        let mapped_ptr = self.slots.acquire_mapped(slot, |reg| {
            let mut req = NvEncMapInputResource {
                version: NV_ENC_MAP_INPUT_RESOURCE_VER,
                registered_resource: reg,
                ..Default::default()
            };
            let sts = unsafe { map_fn(self.encoder, &mut req) };
            if sts != NV_ENC_SUCCESS || req.mapped_resource.is_null() {
                return Err(self.api.err(self.encoder, "nvEncMapInputResource", sts));
            }
            Ok(req.mapped_resource)
        })?;

        let enc_fn = self.api.fn_list.nv_enc_encode_picture.ok_or("missing nvEncEncodePicture")?;
        let key_requested = std::mem::take(&mut self.force_keyframe);
        let completion_event = self.tasks[task_idx].event.map_or(ptr::null_mut(), |h| h.0);

        let mut pic = NvEncPicParams {
            version: NV_ENC_PIC_PARAMS_VER,
            input_width: self.size.0,
            input_height: self.size.1,
            input_pitch: 0,
            encode_pic_flags: if key_requested {
                NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
            } else {
                0
            },
            input_time_stamp: time.max(0) as u64,
            input_duration: duration.max(0) as u64,
            input_buffer: mapped_ptr,
            output_bitstream: self.tasks[task_idx].bitstream,
            completion_event,
            buffer_fmt: NV_ENC_BUFFER_FORMAT_NV12,
            picture_struct: NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };

        for _retry in 0..8 {
            let sts = unsafe { enc_fn(self.encoder, &mut pic) };
            match sts {
                NV_ENC_SUCCESS => {
                    self.pending.push_back(PendingFrame { task_idx, slot, pts: time, duration, ready: false });
                    return Ok(());
                }
                NV_ENC_ERR_ENCODER_BUSY => std::thread::sleep(std::time::Duration::from_millis(1)),
                err => {
                    self.slots.release_mapped(slot, |ptr| {
                        if let Some(f) = unmap_fn {
                            let _ = unsafe { f(self.encoder, ptr) };
                        }
                    });
                    self.free_tasks.push_back(task_idx);
                    return Err(self.api.err(self.encoder, "nvEncEncodePicture", err));
                }
            }
        }

        self.slots.release_mapped(slot, |ptr| {
            if let Some(f) = unmap_fn {
                let _ = unsafe { f(self.encoder, ptr) };
            }
        });
        self.free_tasks.push_back(task_idx);
        Err("NVENC stayed busy after retries".into())
    }

    pub fn pull(&mut self) -> Result<Option<Packet>, String> {
        if !self.front_ready() {
            return Ok(None);
        }
        let front = self.pending.pop_front().expect("checked front");
        let task_idx = front.task_idx;
        let bs_ptr = self.tasks[task_idx].bitstream;

        let lock_fn = self.api.fn_list.nv_enc_lock_bitstream.ok_or("missing nvEncLockBitstream")?;
        let unlock_fn = self.api.fn_list.nv_enc_unlock_bitstream.ok_or("missing nvEncUnlockBitstream")?;
        let mut lock = NvEncLockBitstream {
            version: NV_ENC_LOCK_BITSTREAM_VER,
            output_bitstream: bs_ptr,
            flags: 0,
            ..Default::default()
        };

        let mut sts = unsafe { lock_fn(self.encoder, &mut lock) };
        if sts == NV_ENC_ERR_LOCK_BUSY {
            lock.flags = 0;
            sts = unsafe { lock_fn(self.encoder, &mut lock) };
        }
        if sts != NV_ENC_SUCCESS {
            self.release_task(front);
            return Err(self.api.err(self.encoder, "nvEncLockBitstream", sts));
        }

        let len = lock.bitstream_size_in_bytes as usize;
        let bytes: Arc<[u8]> = if len > 0 && !lock.bitstream_buffer_ptr.is_null() {
            unsafe { std::slice::from_raw_parts(lock.bitstream_buffer_ptr.cast::<u8>(), len) }.into()
        } else {
            Arc::from([])
        };
        let key = matches!(lock.picture_type, NV_ENC_PIC_TYPE_IDR | NV_ENC_PIC_TYPE_I);

        let unlk_sts = unsafe { unlock_fn(self.encoder, bs_ptr) };
        self.release_task(front);
        if unlk_sts != NV_ENC_SUCCESS {
            return Err(self.api.err(self.encoder, "nvEncUnlockBitstream", unlk_sts));
        }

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

        Ok(Some(Packet {
            data: bytes,
            time: front.pts,
            duration: front.duration,
            key,
        }))
    }

    pub fn force_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn drain(&mut self) -> Result<(), String> {
        self.draining = true;
        if !self.drain_sent {
            self.send_eos()?;
        }
        Ok(())
    }

    pub fn output_type(&self) -> Result<IMFMediaType, String> {
        self.output_media_type
            .clone()
            .ok_or_else(|| "NVENC output media type not initialized yet".to_owned())
    }

    fn send_eos(&mut self) -> Result<(), String> {
        self.drain_sent = true;
        let Some(enc_fn) = self.api.fn_list.nv_enc_encode_picture else {
            return Ok(());
        };
        if let Some(ev) = self.eos_event {
            let _ = unsafe { ResetEvent(ev) };
        }
        let mut pic = NvEncPicParams {
            version: NV_ENC_PIC_PARAMS_VER,
            encode_pic_flags: NV_ENC_PIC_FLAG_EOS,
            completion_event: self.eos_event.map_or(ptr::null_mut(), |h| h.0),
            ..Default::default()
        };
        let sts = unsafe { enc_fn(self.encoder, &mut pic) };
        if sts != NV_ENC_SUCCESS && sts != NV_ENC_ERR_NEED_MORE_INPUT {
            return Err(self.api.err(self.encoder, "nvEncEncodePicture(EOS)", sts));
        }
        Ok(())
    }

    fn front_ready(&mut self) -> bool {
        let Some(front) = self.pending.front_mut() else {
            return false;
        };
        if front.ready {
            return true;
        }
        let signaled = match self.tasks[front.task_idx].event {
            Some(ev) => unsafe { WaitForSingleObject(ev, 0) == WAIT_OBJECT_0 },
            None => true,
        };
        if signaled {
            front.ready = true;
        }
        signaled
    }

    fn wait_front(&mut self, timeout_ms: u32) -> Result<(), String> {
        let Some(front) = self.pending.front_mut() else {
            return Ok(());
        };
        if front.ready {
            return Ok(());
        }
        let Some(ev) = self.tasks[front.task_idx].event else {
            front.ready = true;
            return Ok(());
        };
        if unsafe { WaitForSingleObject(ev, timeout_ms) == WAIT_OBJECT_0 } {
            front.ready = true;
            Ok(())
        } else {
            Err("NVENC async completion timed out".into())
        }
    }

    fn wait_task(&self, task_idx: usize, timeout_ms: u32) -> Result<(), String> {
        let Some(ev) = self.tasks[task_idx].event else {
            return Ok(());
        };
        if unsafe { WaitForSingleObject(ev, timeout_ms) == WAIT_OBJECT_0 } {
            Ok(())
        } else {
            Err("NVENC async completion timed out".into())
        }
    }

    fn release_task(&mut self, frame: PendingFrame) {
        let unmap_fn = self.api.fn_list.nv_enc_unmap_input_resource;
        self.slots.release_mapped(frame.slot, |ptr| {
            if let Some(f) = unmap_fn {
                let _ = unsafe { f(self.encoder, ptr) };
            }
        });
        self.free_tasks.push_back(frame.task_idx);
    }

    fn unregister_all_inputs(&mut self) {
        let unmap_fn = self.api.fn_list.nv_enc_unmap_input_resource;
        for slot in 0..self.slots.mapped_ptr.len() {
            while self.slots.map_count[slot] > 0 {
                self.slots.release_mapped(slot, |ptr| {
                    if let Some(f) = unmap_fn {
                        let _ = unsafe { f(self.encoder, ptr) };
                    }
                });
            }
        }
        if let Some(unreg) = self.api.fn_list.nv_enc_unregister_resource {
            for ptr in self.slots.registered.drain(..) {
                if !ptr.is_null() {
                    let _ = unsafe { unreg(self.encoder, ptr) };
                }
            }
        } else {
            self.slots.registered.clear();
        }
        self.slots.mapped_ptr.clear();
        self.slots.map_count.clear();
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        while let Some(frame) = self.pending.pop_front() {
            if !frame.ready {
                let _ = self.wait_task(frame.task_idx, 2_000);
            }
            self.release_task(frame);
        }
        self.unregister_all_inputs();
        if self.drain_sent
            && let Some(ev) = self.eos_event
        {
            let _ = unsafe { WaitForSingleObject(ev, 500) };
        }
        if let Some(ev) = self.eos_event.take() {
            if let Some(unreg_ev) = self.api.fn_list.nv_enc_unregister_async_event {
                let mut req = NvEncEventParams {
                    version: NV_ENC_EVENT_PARAMS_VER,
                    completion_event: ev.0,
                    ..Default::default()
                };
                let _ = unsafe { unreg_ev(self.encoder, &mut req) };
            }
            let _ = unsafe { CloseHandle(ev) };
        }
        for task in self.tasks.drain(..) {
            if let Some(ev) = task.event {
                if let Some(unreg_ev) = self.api.fn_list.nv_enc_unregister_async_event {
                    let mut req = NvEncEventParams {
                        version: NV_ENC_EVENT_PARAMS_VER,
                        completion_event: ev.0,
                        ..Default::default()
                    };
                    let _ = unsafe { unreg_ev(self.encoder, &mut req) };
                }
                let _ = unsafe { CloseHandle(ev) };
            }
            if !task.bitstream.is_null()
                && let Some(destroy_bs) = self.api.fn_list.nv_enc_destroy_bitstream_buffer
            {
                let _ = unsafe { destroy_bs(self.encoder, task.bitstream) };
            }
        }
        if !self.encoder.is_null()
            && let Some(destroy) = self.api.fn_list.nv_enc_destroy_encoder
        {
            let _ = unsafe { destroy(self.encoder) };
            self.encoder = ptr::null_mut();
            ACTIVE_NVENC_SESSIONS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Probes NVIDIA NVENC codec support on `device`, returning `None` when not NVIDIA or DLL absent.
pub fn probe_adapter(device: &ID3D11Device) -> Option<CodecSupport> {
    if ACTIVE_NVENC_SESSIONS.load(Ordering::Acquire) > 0 {
        return None;
    }
    let desc = unsafe { device.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.GetDesc().ok()? };
    if desc.VendorId != NVIDIA_VENDOR_ID {
        return None;
    }
    let api = NvencApi::load().ok()?;
    let encoder = open_session(&api, device).ok()?;
    let guids = supported_encode_guids(&api, encoder);
    if let Some(destroy) = api.fn_list.nv_enc_destroy_encoder {
        let _ = unsafe { destroy(encoder) };
    }
    let guids = guids.ok()?;
    Some(CodecSupport {
        h264: guids.contains(&NV_ENC_CODEC_H264_GUID),
        hevc: guids.contains(&NV_ENC_CODEC_HEVC_GUID),
        av1: guids.contains(&NV_ENC_CODEC_AV1_GUID),
    })
}

fn open_session(api: &NvencApi, device: &ID3D11Device) -> Result<*mut c_void, String> {
    let open_ex = api
        .fn_list
        .nv_enc_open_encode_session_ex
        .ok_or("missing nvEncOpenEncodeSessionEx")?;
    let mut params = NvEncOpenEncodeSessionExParams {
        version: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER,
        device_type: NV_ENC_DEVICE_TYPE_DIRECTX,
        device: device.as_raw(),
        api_version: NVENCAPI_VERSION_12_0,
        ..Default::default()
    };
    let mut encoder = ptr::null_mut();
    let sts = unsafe { open_ex(&mut params, &mut encoder) };
    if sts != NV_ENC_SUCCESS || encoder.is_null() {
        return Err(format!("nvEncOpenEncodeSessionEx failed ({sts})"));
    }
    Ok(encoder)
}

fn supported_encode_guids(api: &NvencApi, encoder: *mut c_void) -> Result<Vec<GUID>, String> {
    let get_count = api.fn_list.nv_enc_get_encode_guid_count.ok_or("missing nvEncGetEncodeGUIDCount")?;
    let get_guids = api.fn_list.nv_enc_get_encode_guids.ok_or("missing nvEncGetEncodeGUIDs")?;
    let mut count = 0u32;
    let sts = unsafe { get_count(encoder, &mut count) };
    if sts != NV_ENC_SUCCESS {
        return Err(api.err(encoder, "nvEncGetEncodeGUIDCount", sts));
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut guids = vec![GUID::zeroed(); count as usize];
    let mut actual = 0u32;
    let sts = unsafe { get_guids(encoder, guids.as_mut_ptr(), count, &mut actual) };
    if sts != NV_ENC_SUCCESS {
        return Err(api.err(encoder, "nvEncGetEncodeGUIDs", sts));
    }
    guids.truncate(actual as usize);
    Ok(guids)
}

fn codec_guid(codec: VideoCodec) -> GUID {
    match codec {
        VideoCodec::H264 => NV_ENC_CODEC_H264_GUID,
        VideoCodec::HEVC => NV_ENC_CODEC_HEVC_GUID,
        VideoCodec::AV1 => NV_ENC_CODEC_AV1_GUID,
    }
}

fn configure_codec_and_rc(config: &mut NvEncConfig, codec: VideoCodec, gop_frames: u32, rc: RateControl) {
    config.profile_guid = match codec {
        VideoCodec::H264 => NV_ENC_H264_PROFILE_HIGH_GUID,
        VideoCodec::HEVC => NV_ENC_HEVC_PROFILE_MAIN_GUID,
        VideoCodec::AV1 => NV_ENC_AV1_PROFILE_MAIN_GUID,
    };
    config.gop_length = gop_frames;
    config.frame_interval_p = 1;
    config.frame_field_mode = NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;

    config.rc_params.version = NV_ENC_RC_PARAMS_VER;
    let rc_clear = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 5) | (1 << 8) | (0xF << 12);
    match rc {
        RateControl::Vbr { bitrate_bps } => {
            config.rc_params.rate_control_mode = NV_ENC_PARAMS_RC_VBR;
            config.rc_params.average_bit_rate = bitrate_bps;
            config.rc_params.max_bit_rate = bitrate_bps.saturating_mul(3) / 2;
            config.rc_params.vbv_buffer_size = bitrate_bps / 2;
            config.rc_params.vbv_initial_delay = bitrate_bps / 4;
            // enableAQ (bit 3) + zeroReorderDelay (bit 9)
            config.rc_params.flags = (config.rc_params.flags & !rc_clear) | (1 << 3) | (1 << 9);
        }
        RateControl::Cqp { qp, .. } => {
            config.rc_params.rate_control_mode = NV_ENC_PARAMS_RC_CONSTQP;
            let q = if codec == VideoCodec::AV1 {
                ((qp.clamp(1, 51) - 1) * 255) / 50
            } else {
                qp.clamp(1, 51)
            };
            config.rc_params.const_qp = NvEncQp {
                qp_inter_p: q,
                qp_inter_b: q,
                qp_intra: q,
            };
            // zeroReorderDelay (bit 9), spatial AQ off in CQP mode
            config.rc_params.flags = (config.rc_params.flags & !rc_clear) | (1 << 9);
        }
    }

    match codec {
        VideoCodec::H264 => unsafe {
            let h264 = &mut config.encode_codec_config.h264;
            h264.idr_period = gop_frames;
            h264.chroma_format_idc = 1;
            // repeatSPSPPS (bit 12), clear disableSPSPPS (bit 7) and hierarchicalBFrames (bit 3)
            h264.flags = (h264.flags & !((1 << 3) | (1 << 7))) | (1 << 12);
            h264.h264_vui_parameters.video_signal_type_present_flag = 1;
            h264.h264_vui_parameters.video_format = 5;
            h264.h264_vui_parameters.video_full_range_flag = 0;
            h264.h264_vui_parameters.colour_description_present_flag = 1;
            h264.h264_vui_parameters.colour_primaries = 1;
            h264.h264_vui_parameters.transfer_characteristics = 1;
            h264.h264_vui_parameters.colour_matrix = 1;
        },
        VideoCodec::HEVC => unsafe {
            let hevc = &mut config.encode_codec_config.hevc;
            hevc.idr_period = gop_frames;
            // chromaFormatIDC = 1 (bits 9..11), pixelBitDepthMinus8 = 0 (bits 11..14),
            // repeatSPSPPS (bit 7), clear disableSPSPPS (bit 6)
            hevc.flags = (hevc.flags & !((1 << 6) | (0b11_111 << 9))) | (1 << 7) | (1 << 9);
            hevc.hevc_vui_parameters.video_signal_type_present_flag = 1;
            hevc.hevc_vui_parameters.video_format = 5;
            hevc.hevc_vui_parameters.video_full_range_flag = 0;
            hevc.hevc_vui_parameters.colour_description_present_flag = 1;
            hevc.hevc_vui_parameters.colour_primaries = 1;
            hevc.hevc_vui_parameters.transfer_characteristics = 1;
            hevc.hevc_vui_parameters.colour_matrix = 1;
        },
        VideoCodec::AV1 => unsafe {
            let av1 = &mut config.encode_codec_config.av1;
            av1.idr_period = gop_frames;
            // outputAnnexBFormat = 0 (bit 0), disableSeqHdr = 0 (bit 4),
            // repeatSeqHdr = 1 (bit 5), chromaFormatIDC = 1 (bits 7..9), 8-bit (bits 12..18)
            av1.flags = (av1.flags & !((1 << 0) | (1 << 4) | (0b11 << 7) | (0b111_111 << 12)))
                | (1 << 5)
                | (1 << 7);
            av1.color_primaries = 1;
            av1.transfer_characteristics = 1;
            av1.matrix_coefficients = 1;
            av1.color_range = 0;
        },
    }
}

fn fetch_sequence_params(api: &NvencApi, encoder: *mut c_void) -> Option<Vec<u8>> {
    let f = api.fn_list.nv_enc_get_sequence_params?;
    let mut buf = [0u8; NV_MAX_SEQ_HDR_LEN];
    let mut out_size = 0u32;
    let mut payload = NvEncSequenceParamPayload {
        version: NV_ENC_SEQUENCE_PARAM_PAYLOAD_VER,
        in_buffer_size: buf.len() as u32,
        spspps_buffer: buf.as_mut_ptr().cast(),
        out_spspps_payload_size: &mut out_size,
        ..Default::default()
    };
    let sts = unsafe { f(encoder, &mut payload) };
    if sts == NV_ENC_SUCCESS && out_size > 0 && (out_size as usize) <= buf.len() {
        Some(buf[..out_size as usize].to_vec())
    } else {
        None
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
        D3D11_SDK_VERSION, D3D11_USAGE_DEFAULT, D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn nvenc_slot_map_refcount_tracks_keepalive_reuse() {
        let mut state = SlotMapState::default();
        let reg_a = 0x100usize as *mut c_void;
        let reg_b = 0x200usize as *mut c_void;
        state.reset(vec![reg_a, reg_b]);

        let mut map_calls = 0usize;
        let mut unmap_calls = 0usize;
        let ptr1 = state
            .acquire_mapped(0, |r| {
                assert_eq!(r, reg_a);
                map_calls += 1;
                Ok(0x1000usize as *mut c_void)
            })
            .unwrap();
        let ptr2 = state
            .acquire_mapped(0, |_| {
                map_calls += 1;
                Ok(0x2000usize as *mut c_void)
            })
            .unwrap();
        assert_eq!(ptr1, ptr2);
        assert_eq!(map_calls, 1);

        state.release_mapped(0, |_| unmap_calls += 1);
        assert_eq!(unmap_calls, 0);
        state.release_mapped(0, |p| {
            assert_eq!(p, ptr1);
            unmap_calls += 1;
        });
        assert_eq!(unmap_calls, 1);

        let ptr3 = state
            .acquire_mapped(0, |_| {
                map_calls += 1;
                Ok(0x3000usize as *mut c_void)
            })
            .unwrap();
        assert_eq!(ptr3, 0x3000usize as *mut c_void);
        assert_eq!(map_calls, 2);
    }

    #[test]
    fn nvenc_encodes_nv12_ring_when_nvidia_gpu_present() {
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
            let mut nvenc = match NvencEncoder::open(
                &device,
                VideoCodec::H264,
                SIZE,
                60,
                RateControl::Vbr { bitrate_bps: 4_000_000 },
                2,
                EncoderPreset::Balanced,
            ) {
                Ok(n) => n,
                Err(e) => return eprintln!("skipped, NVENC unavailable ({e})"),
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
            nvenc.bind_textures(&textures).unwrap();

            let step = TICKS_PER_SECOND / 60;
            let mut packets = Vec::new();
            for i in 0..10i64 {
                converter.convert(i as usize % textures.len()).unwrap();
                if i == 0 {
                    nvenc.force_keyframe();
                }
                loop {
                    match nvenc.next_event().unwrap() {
                        VideoEvent::NeedInput => break,
                        VideoEvent::HaveOutput => packets.extend(nvenc.pull().unwrap()),
                        VideoEvent::Drained | VideoEvent::Other => {}
                    }
                }
                nvenc.push(i as usize % textures.len(), i * step, step).unwrap();
            }
            nvenc.drain().unwrap();
            loop {
                match nvenc.next_event().unwrap() {
                    VideoEvent::HaveOutput => packets.extend(nvenc.pull().unwrap()),
                    VideoEvent::Drained => break,
                    _ => {}
                }
            }
            assert_eq!(packets.len(), 10);
            assert!(packets[0].key);
            let out_type = nvenc.output_type().unwrap();
            let path = std::env::temp_dir().join(format!("slimframes-nvenc-{}.mp4", std::process::id()));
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
