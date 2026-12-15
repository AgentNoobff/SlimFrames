//! Media Foundation video processor, H.264/HEVC/AV1/AAC encoders, and MP4 sink writer.
//! Encoded samples travel as `Packet`s so the same stream feeds both file output and the replay buffer.

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::Foundation::{E_FAIL, LUID, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VIDEO_ENCODER, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC,
    D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIDEO_COLOR,
    D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CAPS, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_MIRROR,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VIEWPORT,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIDevice, IDXGIFactory1,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality, CODECAPI_AVEncCommonQualityVsSpeed,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoEncodeFrameTypeQP, CODECAPI_AVEncVideoEncodeQP, CODECAPI_AVEncVideoForceKeyFrame,
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer, IMFActivate, IMFDXGIDeviceManager,
    IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFSinkWriter, IMFTransform,
    MF_E_NO_EVENTS_AVAILABLE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NONE, MF_EVENT_FLAG_NO_WAIT,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SINK_WRITER_DISABLE_THROTTLING, MF_TRANSCODE_CONTAINERTYPE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFNominalRange_16_235,
    MFSampleExtension_CleanPoint, MFSTARTUP_FULL, MFShutdown, MFStartup, MFT_CATEGORY_AUDIO_ENCODER,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFTEnumEx,
    MFTranscodeContainerType_FMPEG4, MFTranscodeContainerType_MPEG4, MFVideoFormat_AV1, MFVideoFormat_H264,
    MFVideoFormat_H265, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709,
    eAVEncAV1VProfile_Main_420_8, eAVEncCommonRateControlMode_Quality,
    eAVEncCommonRateControlMode_UnconstrainedVBR, eAVEncH264VProfile_High, eAVEncH265VProfile_Main_420_8,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VariantToUInt64};
use windows::core::{GUID, HSTRING, Interface, Result};

use super::{amf, nvenc, qsv};
use crate::config::{EncoderBackend, EncoderPreset, GpuPreference, RateControl, VideoCodec};
use crate::media::{Packet, Stream, TICKS_PER_SECOND};

pub const AUDIO_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u32 = 2;

/// Keeps Media Foundation started while it lives (start-up is reference counted), so a file
/// can still be finished after the encoder that made it is gone.
pub struct Media(());

impl Media {
    pub fn start() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self(()))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

// ------------------------------------------------------------------ colour conversion

/// A GPU video processor from `input`-sized to `output`-sized pictures.
struct Processor {
    video_device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    context1: Option<ID3D11VideoContext1>,
    supports_mirror: bool,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

fn full_rect((w, h): (u32, u32)) -> RECT {
    RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }
}

impl Processor {
    fn new(device: &ID3D11Device, input: (u32, u32), output: (u32, u32)) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let imm = device.GetImmediateContext()?;
            let context: ID3D11VideoContext = imm.cast()?;
            let context1: Option<ID3D11VideoContext1> = imm.cast().ok();
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: input.0,
                InputHeight: input.1,
                OutputFrameRate: rate,
                OutputWidth: output.0,
                OutputHeight: output.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&desc)?;
            let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
            let supports_mirror = context1.is_some()
                && enumerator.GetVideoProcessorCaps(&mut caps).is_ok()
                && (caps.FeatureCaps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_MIRROR.0 as u32 != 0);
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&full_rect(input)));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&full_rect(output)));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&full_rect(output)));
            Ok(Self { video_device, context, context1, supports_mirror, enumerator, processor })
        }
    }

    fn set_mirror(&self, flip_y: bool) {
        if self.supports_mirror
            && let Some(ctx1) = &self.context1
        {
            unsafe { ctx1.VideoProcessorSetStreamMirror(&self.processor, 0, flip_y, false, flip_y) };
        }
    }

    fn input_view(&self, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut view = None;
        unsafe { self.video_device.CreateVideoProcessorInputView(texture, &self.enumerator, &desc, Some(&mut view))? };
        Ok(view.expect("CreateVideoProcessorInputView returned no view"))
    }

    fn output_view(&self, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView> {
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        unsafe { self.video_device.CreateVideoProcessorOutputView(texture, &self.enumerator, &desc, Some(&mut view))? };
        Ok(view.expect("CreateVideoProcessorOutputView returned no view"))
    }

    fn blit(&self, input: &ID3D11VideoProcessorInputView, output: &ID3D11VideoProcessorOutputView) -> Result<()> {
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(input.clone())),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        let result = unsafe { self.context.VideoProcessorBlt(&self.processor, output, 0, std::slice::from_ref(&stream)) };
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        result
    }
}

struct DirectPipeline {
    source_size: (u32, u32),
    src_rect: RECT,
    dst_rect: RECT,
    flip_y: bool,
    processor: Processor,
    outputs: Vec<ID3D11VideoProcessorOutputView>,
    cached_inputs: Vec<(usize, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
}

/// Converts BGRA frames (either from the staging canvas or directly from a capture texture)
/// into NV12 textures at the output size, on the GPU.
pub struct Converter {
    device: ID3D11Device,
    output_size: (u32, u32),
    processor: Processor,
    input: ID3D11VideoProcessorInputView,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    canvas_flip_y: bool,
    direct: Option<DirectPipeline>,
}

impl Converter {
    pub fn new(device: &ID3D11Device, canvas: &ID3D11Texture2D, input: (u32, u32), output: (u32, u32), count: usize, align_16: bool) -> Result<Self> {
        let processor = Processor::new(device, input, output)?;
        // Full-range RGB input to BT.709 limited-range YCbCr output.
        let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
        let bt709_limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
        unsafe {
            processor.context.VideoProcessorSetStreamColorSpace(&processor.processor, 0, &rgb_full);
            processor.context.VideoProcessorSetOutputColorSpace(&processor.processor, &bt709_limited);
        }
        let input = processor.input_view(canvas)?;
        let mut outputs = Vec::with_capacity(count);
        for _ in 0..count {
            let texture = nv12_texture(device, output, align_16)?;
            let view = processor.output_view(&texture)?;
            outputs.push((texture, view));
        }
        Ok(Self {
            device: device.clone(),
            output_size: output,
            processor,
            input,
            outputs,
            canvas_flip_y: false,
            direct: None,
        })
    }

    pub fn supports_mirror(&self) -> bool {
        self.processor.supports_mirror
    }

    pub fn set_canvas_mirror(&mut self, flip_y: bool) {
        if self.canvas_flip_y != flip_y {
            self.processor.set_mirror(flip_y);
            self.canvas_flip_y = flip_y;
        }
    }

    /// Converts the canvas into output texture `slot`.
    pub fn convert(&self, slot: usize) -> Result<()> {
        self.processor.blit(&self.input, &self.outputs[slot].1)
    }

    /// Converts `source` directly into NV12 `slot` using `src_rect` and `dst_rect` with black
    /// background fill, reusing cached input views across rotating capture/hook ring textures.
    pub fn convert_direct(
        &mut self,
        slot: usize,
        source: &ID3D11Texture2D,
        source_size: (u32, u32),
        src_rect: RECT,
        dst_rect: RECT,
        flip_y: bool,
    ) -> Result<()> {
        if self.direct.as_ref().is_none_or(|d| d.source_size != source_size) {
            let processor = Processor::new(&self.device, source_size, self.output_size)?;
            if flip_y && !processor.supports_mirror {
                return Err(windows::core::Error::from(E_FAIL));
            }
            let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let bt709_limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 },
                },
            };
            unsafe {
                let (ctx, p) = (&processor.context, &processor.processor);
                ctx.VideoProcessorSetStreamColorSpace(p, 0, &rgb_full);
                ctx.VideoProcessorSetOutputColorSpace(p, &bt709_limited);
                ctx.VideoProcessorSetOutputBackgroundColor(p, false, &black);
                ctx.VideoProcessorSetStreamSourceRect(p, 0, true, Some(&src_rect));
                ctx.VideoProcessorSetStreamDestRect(p, 0, true, Some(&dst_rect));
            }
            processor.set_mirror(flip_y);
            let mut outputs = Vec::with_capacity(self.outputs.len());
            for (tex, _) in &self.outputs {
                outputs.push(processor.output_view(tex)?);
            }
            self.direct = Some(DirectPipeline {
                source_size,
                src_rect,
                dst_rect,
                flip_y,
                processor,
                outputs,
                cached_inputs: Vec::with_capacity(4),
            });
        } else if let Some(direct) = self.direct.as_mut() {
            if flip_y && !direct.processor.supports_mirror {
                return Err(windows::core::Error::from(E_FAIL));
            }
            unsafe {
                let (ctx, p) = (&direct.processor.context, &direct.processor.processor);
                if direct.src_rect != src_rect {
                    ctx.VideoProcessorSetStreamSourceRect(p, 0, true, Some(&src_rect));
                    direct.src_rect = src_rect;
                }
                if direct.dst_rect != dst_rect {
                    ctx.VideoProcessorSetStreamDestRect(p, 0, true, Some(&dst_rect));
                    direct.dst_rect = dst_rect;
                }
            }
            if direct.flip_y != flip_y {
                direct.processor.set_mirror(flip_y);
                direct.flip_y = flip_y;
            }
        }
        let direct = self.direct.as_mut().expect("direct pipeline initialized");
        let key = source.as_raw() as usize;
        let idx = if let Some(pos) = direct.cached_inputs.iter().position(|(k, _, _)| *k == key) {
            pos
        } else {
            let view = direct.processor.input_view(source)?;
            if direct.cached_inputs.len() >= 4 {
                direct.cached_inputs.remove(0);
            }
            direct.cached_inputs.push((key, source.clone(), view));
            direct.cached_inputs.len() - 1
        };
        direct.processor.blit(&direct.cached_inputs[idx].2, &direct.outputs[slot])
    }

    #[cfg(test)]
    pub fn texture(&self, slot: usize) -> &ID3D11Texture2D {
        &self.outputs[slot].0
    }

    pub fn textures(&self) -> Vec<ID3D11Texture2D> {
        self.outputs.iter().map(|(t, _)| t.clone()).collect()
    }
}

/// Draws a resized source centered on the canvas with black bars around smaller edges.
pub struct Scaler {
    processor: Processor,
    /// Capture textures are copied here first because the video processor cannot read them directly.
    copy: ID3D11Texture2D,
    input: ID3D11VideoProcessorInputView,
    output: ID3D11VideoProcessorOutputView,
    pub size: (u32, u32),
}

impl Scaler {
    pub fn new(device: &ID3D11Device, canvas: &ID3D11Texture2D, size: (u32, u32), canvas_size: (u32, u32), placed: RECT) -> Result<Self> {
        let processor = Processor::new(device, size, canvas_size)?;
        let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
        let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
        unsafe {
            let (context, p) = (&processor.context, &processor.processor);
            context.VideoProcessorSetStreamColorSpace(p, 0, &rgb_full);
            context.VideoProcessorSetOutputColorSpace(p, &rgb_full);
            context.VideoProcessorSetStreamDestRect(p, 0, true, Some(&placed));
            context.VideoProcessorSetOutputBackgroundColor(p, false, &black);
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut copy = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut copy))? };
        let copy = copy.expect("CreateTexture2D returned no texture");
        let input = processor.input_view(&copy)?;
        let output = processor.output_view(canvas)?;
        Ok(Self { processor, copy, input, output, size })
    }

    /// Draws `source`, a `size`-sized picture, onto the canvas.
    pub fn draw(&self, context: &ID3D11DeviceContext, source: &ID3D11Texture2D) -> Result<()> {
        let region = D3D11_BOX { left: 0, top: 0, front: 0, right: self.size.0, bottom: self.size.1, back: 1 };
        unsafe { context.CopySubresourceRegion(&self.copy, 0, 0, 0, 0, source, 0, Some(&region)) };
        self.processor.blit(&self.input, &self.output)
    }
}

const BLIT_VS_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/blit_vs.dxbc"));
const BLIT_PS_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/blit_ps.dxbc"));

/// Fallback quad blit used only when vertical flip is needed without VEBOX mirror support.
pub struct BlitFlip {
    device: ID3D11Device,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    cached_srvs: Vec<(usize, ID3D11Texture2D, ID3D11ShaderResourceView)>,
}

impl BlitFlip {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(BLIT_VS_DXBC, None, Some(&mut vs))?;
            let vs = vs.expect("CreateVertexShader returned no shader");

            let mut ps = None;
            device.CreatePixelShader(BLIT_PS_DXBC, None, Some(&mut ps))?;
            let ps = ps.expect("CreatePixelShader returned no shader");

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cb = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cb))?;
            let cb = cb.expect("CreateBuffer returned no constant buffer");

            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut sampler = None;
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            let sampler = sampler.expect("CreateSamplerState returned no state");

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: false.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut rasterizer = None;
            device.CreateRasterizerState(&rast_desc, Some(&mut rasterizer))?;
            let rasterizer = rasterizer.expect("CreateRasterizerState returned no state");

            Ok(Self {
                device: device.clone(),
                vs,
                ps,
                cb,
                sampler,
                rasterizer,
                cached_srvs: Vec::with_capacity(4),
            })
        }
    }

    pub fn draw(
        &mut self,
        ctx: &ID3D11DeviceContext,
        target: &ID3D11RenderTargetView,
        canvas_size: (u32, u32),
        source: &ID3D11Texture2D,
        placed: RECT,
        flip_y: bool,
    ) -> Result<()> {
        let key = source.as_raw() as usize;
        let idx = if let Some(pos) = self.cached_srvs.iter().position(|(k, _, _)| *k == key) {
            pos
        } else {
            let mut srv = None;
            unsafe { self.device.CreateShaderResourceView(source, None, Some(&mut srv))? };
            if self.cached_srvs.len() >= 4 {
                self.cached_srvs.remove(0);
            }
            self.cached_srvs.push((
                key,
                source.clone(),
                srv.expect("CreateShaderResourceView returned no view"),
            ));
            self.cached_srvs.len() - 1
        };
        let srv = self.cached_srvs[idx].2.clone();
        let (cw, ch) = (canvas_size.0.max(1) as f32, canvas_size.1.max(1) as f32);
        let ndc = [
            (placed.left as f32 / cw) * 2.0 - 1.0,
            1.0 - (placed.top as f32 / ch) * 2.0,
            ((placed.right - placed.left) as f32 / cw) * 2.0,
            -((placed.bottom - placed.top) as f32 / ch) * 2.0,
            if flip_y { 1.0f32 } else { 0.0f32 },
            0.0,
            0.0,
            0.0,
        ];
        unsafe {
            if placed.left != 0 || placed.top != 0 || placed.right != canvas_size.0 as i32 || placed.bottom != canvas_size.1 as i32 {
                ctx.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0]);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(ndc.as_ptr(), mapped.pData.cast::<f32>(), 8);
            ctx.Unmap(&self.cb, 0);

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: cw,
                Height: ch,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.RSSetState(&self.rasterizer);
            ctx.RSSetViewports(Some(std::slice::from_ref(&viewport)));
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetShaderResources(0, Some(&[Some(srv)]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            ctx.Draw(4, 0);
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

fn nv12_texture(device: &ID3D11Device, (w, h): (u32, u32), align_16: bool) -> Result<ID3D11Texture2D> {
    let (tw, th) = if align_16 { (w.next_multiple_of(16), h.next_multiple_of(16)) } else { (w, h) };
    let bind_candidates = [
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        D3D11_BIND_RENDER_TARGET.0 as u32,
    ];
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: tw,
        Height: th,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_candidates[0],
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    let mut last_err = None;
    for bind in bind_candidates {
        desc.BindFlags = bind;
        match unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) } {
            Ok(()) => return Ok(texture.expect("CreateTexture2D returned no texture")),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.expect("bind_candidates is non-empty"))
}

// ------------------------------------------------------------------ Video Encoders

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum EncoderBackendKind {
    Nvenc,
    Amf,
    Qsv,
    Mf,
}

impl EncoderBackendKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVENC",
            Self::Amf => "AMF",
            Self::Qsv => "QuickSync VDEnc",
            Self::Mf => "Media Foundation",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

impl GpuVendor {
    pub fn from_vendor_id(vendor_id: u32) -> Self {
        match vendor_id {
            0x10DE => Self::Nvidia,
            0x1002 => Self::Amd,
            0x8086 => Self::Intel,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CodecSupport {
    pub h264: bool,
    pub hevc: bool,
    pub av1: bool,
}

impl Default for CodecSupport {
    fn default() -> Self {
        Self { h264: true, hevc: false, av1: false }
    }
}

impl CodecSupport {
    pub fn supports(self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::H264 => self.h264,
            VideoCodec::HEVC => self.hevc,
            VideoCodec::AV1 => self.av1,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AdapterCapabilities {
    pub luid: (i32, u32),
    pub vendor: GpuVendor,
    pub name: String,
    pub is_display_adapter: bool,
    pub dedicated_vram: usize,
    pub nvenc: Option<CodecSupport>,
    pub amf: Option<CodecSupport>,
    pub qsv: Option<CodecSupport>,
    pub mf: CodecSupport,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EncoderProbeReport {
    pub ready: bool,
    pub active_adapter_name: String,
    pub active_vendor: GpuVendor,
    pub active_backend: EncoderBackendKind,
    pub codecs: CodecSupport,
    pub has_nvidia: bool,
    pub has_amd: bool,
    pub has_intel: bool,
    pub has_multi_gpu: bool,
    pub dedicated_adapter_name: Option<String>,
}

impl Default for EncoderProbeReport {
    fn default() -> Self {
        Self {
            ready: false,
            active_adapter_name: String::new(),
            active_vendor: GpuVendor::Other,
            active_backend: EncoderBackendKind::Mf,
            codecs: CodecSupport::default(),
            has_nvidia: false,
            has_amd: false,
            has_intel: false,
            has_multi_gpu: false,
            dedicated_adapter_name: None,
        }
    }
}

pub fn luid_key(luid: LUID) -> (i32, u32) {
    (luid.HighPart, luid.LowPart)
}

/// What the video encoder asks for next.
#[derive(Clone, Copy)]
pub enum VideoEvent {
    NeedInput,
    HaveOutput,
    Drained,
    Other,
}

/// Video encoder backed by a hardware MFT on the capture GPU (with Windows software fallback for H.264).
pub struct VideoEncoder {
    mft: IMFTransform,
    /// `None` for the software encoder, which is driven by `next` instead.
    events: Option<IMFMediaEventGenerator>,
    next: Cell<VideoEvent>,
    draining: Cell<bool>,
    codec: Option<ICodecAPI>,
    provides_samples: bool,
    input_buffers: Vec<IMFMediaBuffer>,
    _manager: Option<IMFDXGIDeviceManager>,
    pub name: String,
    /// Dropped last so the MFT shuts down after all other COM references are released.
    _activated: Activated,
}

/// Calls `ShutdownObject` on drop. Releasing interfaces alone is not enough for hardware MFTs,
/// which otherwise keep the D3D device and all its textures alive.
struct Activated(IMFActivate);

impl Drop for Activated {
    fn drop(&mut self) {
        let _ = unsafe { self.0.ShutdownObject() };
    }
}

impl VideoEncoder {
    pub fn new(
        device: &ID3D11Device,
        codec: VideoCodec,
        size: (u32, u32),
        fps: u32,
        rate_control: RateControl,
        gop_seconds: u32,
        preset: EncoderPreset,
    ) -> std::result::Result<Self, String> {
        let adapter = unsafe { device.cast::<IDXGIDevice>().ok().and_then(|d| d.GetAdapter().ok()).and_then(|a| a.GetDesc().ok()).map(|d| d.AdapterLuid) };
        let hardware = unsafe { hardware_encoders(device, codec) }.unwrap_or_default();
        let software = if codec == VideoCodec::H264 {
            unsafe { software_encoders_h264() }.map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        let mut last_error = format!("no {} encoder available", codec.label());
        let mut hardware_failed = false;
        let candidates = hardware.into_iter().map(|a| (a, true)).chain(software.into_iter().map(|a| (a, false)));
        for (activate, hardware) in candidates {
            match unsafe { Self::open(device, &activate, hardware, codec, size, fps, rate_control, gop_seconds, preset) } {
                Ok(encoder) => return Ok(encoder),
                Err(e) => {
                    if hardware {
                        hardware_failed = true;
                    }
                    last_error = e.to_string();
                }
            }
        }
        if hardware_failed
            && let Some(luid) = adapter
        {
            invalidate_codec_cache(luid, codec);
        }
        Err(last_error)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn open(
        device: &ID3D11Device,
        activate: &IMFActivate,
        hardware: bool,
        video_codec: VideoCodec,
        size: (u32, u32),
        fps: u32,
        rate_control: RateControl,
        gop_seconds: u32,
        preset: EncoderPreset,
    ) -> Result<Self> {
        unsafe {
            let name = string_attribute(activate, &MFT_FRIENDLY_NAME_Attribute)
                .unwrap_or_else(|| format!("{} (software)", video_codec.label()));
            let mft: IMFTransform = activate.ActivateObject()?;
            // Shuts it down also if setting it up fails below.
            let activated = Activated(activate.clone());
            let manager = if hardware {
                mft.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                let mut token = 0;
                let mut manager = None;
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager = manager.expect("MFCreateDXGIDeviceManager returned no manager");
                manager.ResetDevice(device, token)?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
                Some(manager)
            } else {
                None
            };

            // Encoders ignore unsupported codec properties and keep their defaults.
            let codec = mft.cast::<ICodecAPI>().ok();
            if let Some(codec) = &codec {
                let set = |key: &GUID, value: u32| codec.SetValue(key, &VARIANT::from(value));
                configure_rate_control(codec, video_codec, rate_control);
                // Keyframe every 1-2 s so replays and new recordings start promptly.
                let _ = set(&CODECAPI_AVEncMPVGOPSize, fps * gop_seconds.clamp(1, 2));
                // Disable B-frames and look-ahead reordering while allowing asynchronous pipelining
                // in the hardware MFT (LowLatency=true serializes Intel QuickSync to ~40 FPS at 1080p).
                let _ = set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                let quality_vs_speed = match preset {
                    EncoderPreset::Fast => 0,
                    EncoderPreset::Balanced => 50,
                    EncoderPreset::Quality => 100,
                };
                let _ = set(&CODECAPI_AVEncCommonQualityVsSpeed, quality_vs_speed);
                let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(false));
            }

            let nominal_bitrate = match rate_control {
                RateControl::Vbr { bitrate_bps } => bitrate_bps,
                RateControl::Cqp { nominal_bitrate_bps, .. } => nominal_bitrate_bps,
            };
            set_output_type(&mft, video_codec, size, fps, nominal_bitrate)?;

            let mut input = None;
            for i in 0.. {
                let Ok(candidate) = mft.GetInputAvailableType(0, i) else { break };
                if candidate.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    input = Some(candidate);
                    break;
                }
            }
            let input = input.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
            input.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            input.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            mft.SetInputType(0, &input, 0)?;

            // Several hardware MFTs reset dynamic QP properties during type negotiation.
            if let (Some(codec), RateControl::Cqp { qp, .. }) = (&codec, rate_control) {
                apply_cqp_values(codec, video_codec, qp);
            }

            let provides_samples = mft.GetOutputStreamInfo(0)?.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                events: if hardware { Some(mft.cast()?) } else { None },
                next: Cell::new(VideoEvent::NeedInput),
                draining: Cell::new(false),
                codec,
                mft,
                provides_samples,
                input_buffers: Vec::new(),
                _manager: manager,
                name,
                _activated: activated,
            })
        }
    }

    /// Blocks until the encoder emits an event. `MEError` or a failed status must abort immediately.
    pub fn next_event(&self) -> Result<VideoEvent> {
        let Some(events) = &self.events else { return Ok(self.next.get()) };
        let event = unsafe { events.GetEvent(MF_EVENT_FLAG_NONE)? };
        decode_event(&event)
    }

    /// Returns an already-queued encoder event without blocking, or `None` if none is waiting.
    pub fn try_next_event(&self) -> Result<Option<VideoEvent>> {
        let Some(events) = &self.events else { return Ok(None) };
        let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(ev) => ev,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(None),
            Err(e) => return Err(e),
        };
        decode_event(&event).map(Some)
    }

    /// Pre-allocates DXGI surface buffer wrappers for the NV12 ring to avoid per-frame COM churn.
    pub fn bind_textures(&mut self, textures: &[ID3D11Texture2D]) -> Result<()> {
        self.input_buffers.clear();
        self.input_buffers.reserve(textures.len());
        unsafe {
            for texture in textures {
                let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
                buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
                self.input_buffers.push(buffer);
            }
        }
        Ok(())
    }

    /// Hands an NV12 frame at `slot` to the encoder (only after a `NeedInput` event).
    pub fn push_slot(&self, slot: usize, texture: &ID3D11Texture2D, time: i64, duration: i64) -> Result<()> {
        if let Some(buffer) = self.input_buffers.get(slot) {
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(buffer)?;
                sample.SetSampleTime(time)?;
                sample.SetSampleDuration(duration)?;
                self.mft.ProcessInput(0, &sample, 0)?;
            }
            self.next.set(VideoEvent::HaveOutput);
            return Ok(());
        }
        self.push(texture, time, duration)
    }

    /// Hands an NV12 frame to the encoder (only after a `NeedInput` event).
    pub fn push(&self, texture: &ID3D11Texture2D, time: i64, duration: i64) -> Result<()> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.next.set(VideoEvent::HaveOutput);
        Ok(())
    }

    /// Pulls an encoded frame after `HaveOutput`, or returns `None` when none is ready.
    pub fn pull(&self) -> Result<Option<Packet>> {
        match unsafe { pull(&self.mft, self.provides_samples)? } {
            Pulled::Packet(packet) => Ok(Some(packet)),
            Pulled::FormatChanged => Ok(None),
            Pulled::NeedInput => {
                self.next.set(if self.draining.get() { VideoEvent::Drained } else { VideoEvent::NeedInput });
                Ok(None)
            }
        }
    }

    /// Makes the next frame a keyframe, so a recording can start right away.
    pub fn force_keyframe(&self) {
        if let Some(codec) = &self.codec {
            let _ = unsafe { codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) };
        }
    }

    /// Requests remaining buffered frames before a `Drained` event.
    pub fn drain(&self) -> Result<()> {
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        self.draining.set(true);
        self.next.set(VideoEvent::HaveOutput);
        Ok(())
    }

    /// The stream description for the MP4 writer, with the codec parameters once known.
    pub fn output_type(&self) -> Result<IMFMediaType> {
        unsafe { self.mft.GetOutputCurrentType(0) }
    }
}

fn decode_event(event: &windows::Win32::Media::MediaFoundation::IMFMediaEvent) -> Result<VideoEvent> {
    use windows::Win32::Media::MediaFoundation::{
        MEError, METransformDrainComplete, METransformHaveOutput, METransformNeedInput,
    };
    unsafe { event.GetStatus()? }.ok()?;
    Ok(match unsafe { event.GetType()? } {
        t if t == MEError.0 as u32 => return Err(E_FAIL.into()),
        t if t == METransformNeedInput.0 as u32 => VideoEvent::NeedInput,
        t if t == METransformHaveOutput.0 as u32 => VideoEvent::HaveOutput,
        t if t == METransformDrainComplete.0 as u32 => VideoEvent::Drained,
        _ => VideoEvent::Other,
    })
}

pub fn default_mpeg2_profile(codec: VideoCodec) -> u32 {
    match codec {
        VideoCodec::H264 => eAVEncH264VProfile_High.0 as u32,
        VideoCodec::HEVC => eAVEncH265VProfile_Main_420_8.0 as u32,
        VideoCodec::AV1 => eAVEncAV1VProfile_Main_420_8.0 as u32,
    }
}

pub fn build_encoded_video_type(
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    bitrate: u32,
    profile: Option<u32>,
    seq_header: &[u8],
) -> Result<IMFMediaType> {
    unsafe {
        let subtype = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::HEVC => MFVideoFormat_HEVC,
            VideoCodec::AV1 => MFVideoFormat_AV1,
        };
        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        output.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
        output.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if let Some(profile) = profile {
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
        }
        // Signalled in the stream, so players do not have to guess the colours.
        output.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        output.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        output.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        output.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        if !seq_header.is_empty() {
            output.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, seq_header)?;
        }
        Ok(output)
    }
}

/// Builds an ISO BMFF `av1C` box payload from the first AV1 sequence header OBU in `bitstream`.
pub fn build_av1_codec_config_from_obu(bitstream: &[u8]) -> Option<Vec<u8>> {
    let seq_obu = find_av1_sequence_header_obu(bitstream)?;
    let header = seq_obu[0];
    let has_ext = (header & 0x04) != 0;
    let has_size = (header & 0x02) != 0;
    let mut off = 1 + usize::from(has_ext);
    let payload = if has_size {
        let (sz, leb_len) = read_leb128(seq_obu.get(off..)?)?;
        off += leb_len;
        seq_obu.get(off..off + sz)?
    } else {
        seq_obu.get(off..)?
    };
    let mut r = BitReader::new(payload);
    let seq_profile = r.read_bits(3)? as u8;
    let _still_picture = r.read_bits(1)?;
    let reduced_still_picture_header = r.read_bits(1)? != 0;

    let mut seq_level_idx_0 = 0u8;
    let mut seq_tier_0 = 0u8;
    if reduced_still_picture_header {
        seq_level_idx_0 = r.read_bits(5)? as u8;
    } else {
        let timing_info_present = r.read_bits(1)? != 0;
        let mut decoder_model_info_present = false;
        let mut buffer_delay_len = 0u32;
        if timing_info_present {
            r.skip_bits(64)?;
            if r.read_bits(1)? != 0 {
                r.skip_uvlc()?;
            }
            decoder_model_info_present = r.read_bits(1)? != 0;
            if decoder_model_info_present {
                buffer_delay_len = r.read_bits(5)? + 1;
                r.skip_bits(42)?;
            }
        }
        let initial_display_delay_present = r.read_bits(1)? != 0;
        let operating_points_cnt_minus_1 = r.read_bits(5)?;
        for i in 0..=operating_points_cnt_minus_1 {
            r.skip_bits(12)?;
            let level = r.read_bits(5)? as u8;
            let tier = if level > 7 { r.read_bits(1)? as u8 } else { 0 };
            if i == 0 {
                seq_level_idx_0 = level;
                seq_tier_0 = tier;
            }
            if decoder_model_info_present && r.read_bits(1)? != 0 {
                r.skip_bits(2 * buffer_delay_len + 1)?;
            }
            if initial_display_delay_present && r.read_bits(1)? != 0 {
                r.skip_bits(4)?;
            }
        }
    }

    let frame_w_bits = r.read_bits(4)? + 1;
    let frame_h_bits = r.read_bits(4)? + 1;
    r.skip_bits(frame_w_bits + frame_h_bits)?;
    if !reduced_still_picture_header && r.read_bits(1)? != 0 {
        r.skip_bits(7)?;
    }
    r.skip_bits(3)?;
    let mut enable_order_hint = false;
    if !reduced_still_picture_header {
        r.skip_bits(4)?;
        enable_order_hint = r.read_bits(1)? != 0;
        if enable_order_hint {
            r.skip_bits(2)?;
        }
        let force_screen_tools = if r.read_bits(1)? != 0 { 2 } else { r.read_bits(1)? };
        if force_screen_tools > 0 && r.read_bits(1)? == 0 {
            r.skip_bits(1)?;
        }
        if enable_order_hint {
            r.skip_bits(3)?;
        }
    }
    let _ = enable_order_hint;
    r.skip_bits(3)?;

    let high_bitdepth = r.read_bits(1)? as u8;
    let twelve_bit = if seq_profile == 2 && high_bitdepth != 0 { r.read_bits(1)? as u8 } else { 0 };
    let monochrome = if seq_profile != 1 { r.read_bits(1)? as u8 } else { 0 };
    let (subsampling_x, subsampling_y, chroma_sample_position) = if monochrome != 0 {
        (1u8, 1u8, 0u8)
    } else {
        let color_desc_present = r.read_bits(1)? != 0;
        let (cp, tc, mc) = if color_desc_present {
            (r.read_bits(8)?, r.read_bits(8)?, r.read_bits(8)?)
        } else {
            (2, 2, 2)
        };
        if cp == 1 && tc == 13 && mc == 0 {
            (0, 0, 0)
        } else {
            let _color_range = r.read_bits(1)?;
            let (sx, sy) = if seq_profile == 0 {
                (1, 1)
            } else if seq_profile == 1 {
                (0, 0)
            } else if twelve_bit != 0 {
                let sx = r.read_bits(1)? as u8;
                let sy = if sx != 0 { r.read_bits(1)? as u8 } else { 0 };
                (sx, sy)
            } else {
                (1, 0)
            };
            let csp = if sx != 0 && sy != 0 { r.read_bits(2)? as u8 } else { 0 };
            (sx, sy, csp)
        }
    };

    let mut out = Vec::with_capacity(4 + seq_obu.len());
    out.push(0x81);
    out.push(((seq_profile & 0x07) << 5) | (seq_level_idx_0 & 0x1F));
    out.push(
        ((seq_tier_0 & 0x01) << 7)
            | ((high_bitdepth & 0x01) << 6)
            | ((twelve_bit & 0x01) << 5)
            | ((monochrome & 0x01) << 4)
            | ((subsampling_x & 0x01) << 3)
            | ((subsampling_y & 0x01) << 2)
            | (chroma_sample_position & 0x03),
    );
    out.push(0x00);
    if has_size {
        out.extend_from_slice(seq_obu);
    } else {
        out.push(header | 0x02);
        if has_ext {
            out.push(seq_obu[1]);
        }
        write_leb128(payload.len(), &mut out);
        out.extend_from_slice(payload);
    }
    Some(out)
}

fn find_av1_sequence_header_obu(mut data: &[u8]) -> Option<&[u8]> {
    while !data.is_empty() {
        let header = data[0];
        let obu_type = (header >> 3) & 0x0F;
        let has_ext = (header & 0x04) != 0;
        let has_size = (header & 0x02) != 0;
        let mut off = 1 + usize::from(has_ext);
        if off > data.len() {
            return None;
        }
        if !has_size {
            return (obu_type == 1).then_some(data);
        }
        let (size, leb_len) = read_leb128(&data[off..])?;
        off += leb_len;
        let end = off.checked_add(size)?;
        if end > data.len() {
            return None;
        }
        if obu_type == 1 {
            return Some(&data[..end]);
        }
        data = &data[end..];
    }
    None
}

fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (i, &b) in data.iter().take(8).enumerate() {
        value |= usize::from(b & 0x7F).checked_shl((i * 7) as u32)?;
        if (b & 0x80) == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn write_leb128(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, count: u32) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        if count > 32 || self.bit_pos.checked_add(count as usize)? > self.data.len() * 8 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit_pos / 8];
            let shift = 7 - (self.bit_pos % 8);
            val = (val << 1) | u32::from((byte >> shift) & 1);
            self.bit_pos += 1;
        }
        Some(val)
    }

    fn skip_bits(&mut self, count: u32) -> Option<()> {
        let next = self.bit_pos.checked_add(count as usize)?;
        if next > self.data.len() * 8 {
            return None;
        }
        self.bit_pos = next;
        Some(())
    }

    fn skip_uvlc(&mut self) -> Option<()> {
        let mut leading_zeros = 0u32;
        while self.read_bits(1)? == 0 {
            leading_zeros += 1;
            if leading_zeros >= 32 {
                return Some(());
            }
        }
        self.skip_bits(leading_zeros)
    }
}

unsafe fn set_output_type(
    mft: &IMFTransform,
    codec: VideoCodec,
    size: (u32, u32),
    fps: u32,
    bitrate: u32,
) -> Result<()> {
    let first = build_encoded_video_type(codec, size, fps, bitrate, Some(default_mpeg2_profile(codec)), &[])?;
    match unsafe { mft.SetOutputType(0, &first, 0) } {
        Ok(()) => Ok(()),
        Err(_) if codec != VideoCodec::H264 => {
            let fallback = build_encoded_video_type(codec, size, fps, bitrate, None, &[])?;
            unsafe { mft.SetOutputType(0, &fallback, 0) }
        }
        Err(e) => Err(e),
    }
}

unsafe fn configure_rate_control(codec: &ICodecAPI, video_codec: VideoCodec, rate_control: RateControl) {
    unsafe {
        match rate_control {
            RateControl::Vbr { bitrate_bps } => {
                let _ = codec.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32),
                );
                let _ = codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate_bps));
            }
            RateControl::Cqp { qp, .. } => {
                let _ = codec.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_Quality.0 as u32),
                );
                let quality = ((51 - qp.clamp(1, 51)) * 100 / 50).clamp(1, 100);
                let _ = codec.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(quality));
                apply_cqp_values(codec, video_codec, qp);
            }
        }
    }
}

unsafe fn apply_cqp_values(codec: &ICodecAPI, video_codec: VideoCodec, qp: u32) {
    let default_max = if video_codec == VideoCodec::AV1 { 255 } else { 51 };
    let (min_qp, max_qp) = unsafe { qp_bounds(codec, default_max) };
    let scaled = scale_qp(qp, min_qp, max_qp);
    let _ = unsafe { codec.SetValue(&CODECAPI_AVEncVideoEncodeQP, &VARIANT::from(scaled)) };
    let _ = unsafe { codec.SetValue(&CODECAPI_AVEncVideoEncodeFrameTypeQP, &VARIANT::from(pack_frame_type_qp(scaled))) };
}

unsafe fn qp_bounds(codec: &ICodecAPI, default_max: u64) -> (u64, u64) {
    let (mut vmin, mut vmax, mut vstep) = (VARIANT::default(), VARIANT::default(), VARIANT::default());
    if unsafe { codec.GetParameterRange(&CODECAPI_AVEncVideoEncodeQP, &mut vmin, &mut vmax, &mut vstep) }.is_err() {
        return (0, default_max);
    }
    let min_raw = unsafe { VariantToUInt64(&vmin) }.unwrap_or(0) & 0xFFFF;
    let max_raw = unsafe { VariantToUInt64(&vmax) }.unwrap_or(default_max) & 0xFFFF;
    if max_raw > min_raw { (min_raw, max_raw) } else { (0, default_max) }
}

fn scale_qp(qp: u32, min_qp: u64, max_qp: u64) -> u64 {
    let qp = u64::from(qp.clamp(1, 51));
    let mapped = min_qp + (qp - 1) * (max_qp - min_qp) / 50;
    mapped.clamp(min_qp, max_qp)
}

/// Packs I, P, and B frame QPs into the lower 48 bits while keeping bits 48..63 reserved as zero.
fn pack_frame_type_qp(qp: u64) -> u64 {
    let q = qp & 0xFFFF;
    q | (q << 16) | (q << 32)
}

/// Cached Media Foundation hardware encoders per adapter with Media Foundation kept alive.
struct Listed {
    adapter: LUID,
    encoders: [Vec<IMFActivate>; 3],
    _media: Media,
}

// Media Foundation's activation objects are free-threaded.
unsafe impl Send for Listed {}

struct ProbeCache {
    adapters: Vec<AdapterCapabilities>,
    monitors: Vec<(isize, (i32, u32))>,
}

static LISTED: Mutex<Vec<Listed>> = Mutex::new(Vec::new());
static FAILED_BACKENDS: Mutex<Vec<((i32, u32), EncoderBackendKind, VideoCodec)>> = Mutex::new(Vec::new());
static PROBE_CACHE: Mutex<Option<ProbeCache>> = Mutex::new(None);

fn codec_index(codec: VideoCodec) -> usize {
    match codec {
        VideoCodec::H264 => 0,
        VideoCodec::HEVC => 1,
        VideoCodec::AV1 => 2,
    }
}

fn invalidate_codec_cache(adapter: LUID, codec: VideoCodec) {
    let mut listed = LISTED.lock().unwrap();
    if let Some(entry) = listed.iter_mut().find(|l| l.adapter == adapter) {
        entry.encoders[codec_index(codec)].clear();
    }
    mark_backend_codec_unsupported(adapter, EncoderBackendKind::Mf, codec);
}

pub fn mark_backend_codec_unsupported(luid: LUID, backend: EncoderBackendKind, codec: VideoCodec) {
    if backend == EncoderBackendKind::Mf && codec == VideoCodec::H264 {
        return;
    }
    let key = (luid_key(luid), backend, codec);
    let mut failed = FAILED_BACKENDS.lock().unwrap();
    if !failed.contains(&key) {
        failed.push(key);
    }
}

#[allow(dead_code)]
pub fn mark_codec_unsupported(codec: VideoCodec) {
    if codec == VideoCodec::H264 {
        return;
    }
    let listed = LISTED.lock().unwrap();
    let Some(first) = listed.first() else {
        return;
    };
    let luid = first.adapter;
    drop(listed);
    mark_backend_codec_unsupported(luid, EncoderBackendKind::Mf, codec);
}

fn is_failed(
    failed: &[((i32, u32), EncoderBackendKind, VideoCodec)],
    luid: (i32, u32),
    backend: EncoderBackendKind,
    codec: VideoCodec,
) -> bool {
    failed.contains(&(luid, backend, codec))
}

fn filtered_support(
    support: CodecSupport,
    luid: (i32, u32),
    backend: EncoderBackendKind,
    failed: &[((i32, u32), EncoderBackendKind, VideoCodec)],
) -> CodecSupport {
    CodecSupport {
        h264: support.h264 && !is_failed(failed, luid, backend, VideoCodec::H264),
        hevc: support.hevc && !is_failed(failed, luid, backend, VideoCodec::HEVC),
        av1: support.av1 && !is_failed(failed, luid, backend, VideoCodec::AV1),
    }
}

fn backend_support(
    adapter: &AdapterCapabilities,
    backend: EncoderBackendKind,
    failed: &[((i32, u32), EncoderBackendKind, VideoCodec)],
) -> Option<CodecSupport> {
    let raw = match backend {
        EncoderBackendKind::Nvenc => adapter.nvenc?,
        EncoderBackendKind::Amf => adapter.amf?,
        EncoderBackendKind::Qsv => adapter.qsv?,
        EncoderBackendKind::Mf => adapter.mf,
    };
    Some(filtered_support(raw, adapter.luid, backend, failed))
}

fn pick_display_adapter<'a>(adapters: &'a [AdapterCapabilities], display_luid: Option<(i32, u32)>) -> Option<&'a AdapterCapabilities> {
    if let Some(target) = display_luid
        && let Some(found) = adapters.iter().find(|a| a.luid == target)
    {
        return Some(found);
    }
    adapters.iter().find(|a| a.is_display_adapter).or_else(|| adapters.first())
}

fn pick_dedicated_adapter(adapters: &[AdapterCapabilities]) -> Option<&AdapterCapabilities> {
    adapters
        .iter()
        .filter(|a| matches!(a.vendor, GpuVendor::Nvidia | GpuVendor::Amd) && a.dedicated_vram > 0)
        .max_by_key(|a| a.dedicated_vram)
        .or_else(|| adapters.iter().filter(|a| !a.is_display_adapter && a.dedicated_vram > 0).max_by_key(|a| a.dedicated_vram))
}

fn adapter_supports_codec_any(
    adapter: &AdapterCapabilities,
    codec: VideoCodec,
    qsv_low_power: bool,
    failed: &[((i32, u32), EncoderBackendKind, VideoCodec)],
) -> bool {
    let mut kinds = Vec::with_capacity(4);
    if adapter.nvenc.is_some() {
        kinds.push(EncoderBackendKind::Nvenc);
    }
    if adapter.amf.is_some() {
        kinds.push(EncoderBackendKind::Amf);
    }
    if qsv_low_power && adapter.qsv.is_some() {
        kinds.push(EncoderBackendKind::Qsv);
    }
    kinds.push(EncoderBackendKind::Mf);
    kinds
        .into_iter()
        .filter_map(|k| backend_support(adapter, k, failed))
        .any(|s| s.supports(codec))
}

fn preferred_backends_for_adapter(
    adapter: &AdapterCapabilities,
    backend: EncoderBackend,
    qsv_low_power: bool,
) -> Vec<EncoderBackendKind> {
    let explicit = match backend {
        EncoderBackend::Auto => None,
        EncoderBackend::Nvenc => Some(EncoderBackendKind::Nvenc),
        EncoderBackend::Amf => Some(EncoderBackendKind::Amf),
        EncoderBackend::Qsv => Some(EncoderBackendKind::Qsv),
        EncoderBackend::Mf => Some(EncoderBackendKind::Mf),
    };
    if let Some(kind) = explicit {
        if kind == EncoderBackendKind::Mf {
            return vec![EncoderBackendKind::Mf];
        }
        return vec![kind, EncoderBackendKind::Mf];
    }
    let mut order = Vec::with_capacity(4);
    if adapter.nvenc.is_some() {
        order.push(EncoderBackendKind::Nvenc);
    }
    if adapter.amf.is_some() {
        order.push(EncoderBackendKind::Amf);
    }
    if qsv_low_power && adapter.qsv.is_some() {
        order.push(EncoderBackendKind::Qsv);
    }
    order.push(EncoderBackendKind::Mf);
    order
}

/// Resolves the active adapter, backend, and codec support purely in memory from startup probe data.
pub fn resolve_probe_report(
    adapters: &[AdapterCapabilities],
    failed: &[((i32, u32), EncoderBackendKind, VideoCodec)],
    display_luid: Option<(i32, u32)>,
    backend: EncoderBackend,
    gpu: GpuPreference,
    codec: VideoCodec,
    qsv_low_power: bool,
) -> EncoderProbeReport {
    let Some(display) = pick_display_adapter(adapters, display_luid) else {
        return EncoderProbeReport::default();
    };
    let dedicated = pick_dedicated_adapter(adapters);
    let intel_qsv = adapters.iter().find(|a| a.qsv.is_some());
    let has_nvidia = adapters.iter().any(|a| a.vendor == GpuVendor::Nvidia);
    let has_amd = adapters.iter().any(|a| a.vendor == GpuVendor::Amd);
    let has_intel = adapters.iter().any(|a| a.vendor == GpuVendor::Intel);
    let has_multi_gpu = adapters.len() > 1;
    let dedicated_adapter_name = dedicated.map(|a| a.name.clone());

    let selected = match gpu {
        GpuPreference::Display => display,
        GpuPreference::Dedicated => dedicated.unwrap_or(display),
        GpuPreference::Auto => {
            if backend == EncoderBackend::Qsv && display.qsv.is_none()
                && let Some(qsv_ad) = intel_qsv
            {
                qsv_ad
            } else if let Some(ded) = dedicated.filter(|d| d.luid != display.luid) {
                let explicit_dgpu_backend = (backend == EncoderBackend::Nvenc && display.nvenc.is_none() && ded.nvenc.is_some())
                    || (backend == EncoderBackend::Amf && display.amf.is_none() && ded.amf.is_some());
                let codec_upgrade = backend == EncoderBackend::Auto
                    && !adapter_supports_codec_any(display, codec, qsv_low_power, failed)
                    && adapter_supports_codec_any(ded, codec, qsv_low_power, failed);
                if explicit_dgpu_backend || codec_upgrade {
                    ded
                } else {
                    display
                }
            } else {
                display
            }
        }
    };

    let order = preferred_backends_for_adapter(selected, backend, qsv_low_power);
    let active_backend = order
        .iter()
        .copied()
        .find(|&kind| backend_support(selected, kind, failed).is_some_and(|s| s.supports(codec)))
        .or_else(|| order.iter().copied().find(|&kind| backend_support(selected, kind, failed).is_some()))
        .unwrap_or(EncoderBackendKind::Mf);

    let codecs = if backend == EncoderBackend::Auto {
        let mut combined = backend_support(selected, EncoderBackendKind::Mf, failed).unwrap_or_default();
        for kind in &order {
            if let Some(sup) = backend_support(selected, *kind, failed) {
                combined.h264 |= sup.h264;
                combined.hevc |= sup.hevc;
                combined.av1 |= sup.av1;
            }
        }
        if gpu == GpuPreference::Auto
            && let Some(ded) = dedicated.filter(|d| d.luid != selected.luid)
        {
            for kind in preferred_backends_for_adapter(ded, backend, qsv_low_power) {
                if let Some(sup) = backend_support(ded, kind, failed) {
                    combined.h264 |= sup.h264;
                    combined.hevc |= sup.hevc;
                    combined.av1 |= sup.av1;
                }
            }
        }
        combined
    } else {
        let requested = match backend {
            EncoderBackend::Nvenc => EncoderBackendKind::Nvenc,
            EncoderBackend::Amf => EncoderBackendKind::Amf,
            EncoderBackend::Qsv => EncoderBackendKind::Qsv,
            EncoderBackend::Mf => EncoderBackendKind::Mf,
            EncoderBackend::Auto => EncoderBackendKind::Mf,
        };
        backend_support(selected, requested, failed)
            .unwrap_or_else(|| backend_support(selected, EncoderBackendKind::Mf, failed).unwrap_or_default())
    };

    EncoderProbeReport {
        ready: true,
        active_adapter_name: selected.name.clone(),
        active_vendor: selected.vendor,
        active_backend,
        codecs,
        has_nvidia,
        has_amd,
        has_intel,
        has_multi_gpu,
        dedicated_adapter_name,
    }
}

pub fn current_probe_report(
    monitor_handle: Option<isize>,
    backend: EncoderBackend,
    gpu: GpuPreference,
    codec: VideoCodec,
    qsv_low_power: bool,
) -> EncoderProbeReport {
    let cache = PROBE_CACHE.lock().unwrap();
    let Some(cache) = cache.as_ref() else {
        return EncoderProbeReport::default();
    };
    let display_luid = monitor_handle
        .and_then(|h| cache.monitors.iter().find(|&&(m, _)| m == h).map(|&(_, luid)| luid));
    let failed = FAILED_BACKENDS.lock().unwrap();
    resolve_probe_report(&cache.adapters, &failed, display_luid, backend, gpu, codec, qsv_low_power)
}

pub fn resolve_encode_adapter_luid(
    capture_luid: LUID,
    display_luid: Option<LUID>,
    is_window_capture: bool,
    backend: EncoderBackend,
    gpu: GpuPreference,
    codec: VideoCodec,
    qsv_low_power: bool,
) -> Option<LUID> {
    let cache = PROBE_CACHE.lock().unwrap();
    let cache = cache.as_ref()?;
    let failed = FAILED_BACKENDS.lock().unwrap();
    let adapters = &cache.adapters;
    let display_key = display_luid.map(luid_key);
    let capture_key = luid_key(capture_luid);
    let display_adapter = display_key
        .and_then(|k| adapters.iter().find(|a| a.luid == k))
        .or_else(|| adapters.iter().find(|a| a.luid == capture_key))?;
    let capture_adapter = adapters.iter().find(|a| a.luid == capture_key).unwrap_or(display_adapter);
    let auto_base = if is_window_capture { capture_adapter } else { display_adapter };
    let dedicated = pick_dedicated_adapter(adapters);
    let intel_qsv = adapters.iter().find(|a| a.qsv.is_some());
    let selected = match gpu {
        GpuPreference::Display => display_adapter,
        GpuPreference::Dedicated => dedicated.unwrap_or(capture_adapter),
        GpuPreference::Auto => {
            if backend == EncoderBackend::Qsv && auto_base.qsv.is_none()
                && let Some(qsv_ad) = intel_qsv
            {
                qsv_ad
            } else if let Some(ded) = dedicated.filter(|d| d.luid != auto_base.luid) {
                let explicit_dgpu_backend = (backend == EncoderBackend::Nvenc && auto_base.nvenc.is_none() && ded.nvenc.is_some())
                    || (backend == EncoderBackend::Amf && auto_base.amf.is_none() && ded.amf.is_some());
                let codec_upgrade = backend == EncoderBackend::Auto
                    && !adapter_supports_codec_any(auto_base, codec, qsv_low_power, &failed)
                    && adapter_supports_codec_any(ded, codec, qsv_low_power, &failed);
                if explicit_dgpu_backend || codec_upgrade {
                    ded
                } else {
                    auto_base
                }
            } else {
                auto_base
            }
        }
    };
    Some(LUID { LowPart: selected.luid.1, HighPart: selected.luid.0 })
}

/// Encoders of the GPU the device (and so every frame) lives on.
unsafe fn hardware_encoders(device: &ID3D11Device, codec: VideoCodec) -> Result<Vec<IMFActivate>> {
    let adapter = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? }.AdapterLuid;
    hardware_encoders_of(adapter, codec)
}

fn hardware_encoders_of(adapter: LUID, codec: VideoCodec) -> Result<Vec<IMFActivate>> {
    let mut listed = LISTED.lock().unwrap();
    if let Some(cached) = listed.iter().find(|l| l.adapter == adapter) {
        return Ok(cached.encoders[codec_index(codec)].clone());
    }
    let media = Media::start()?;
    let h264 = unsafe { enum_hardware(adapter, &[MFVideoFormat_H264]) }.unwrap_or_default();
    let hevc = unsafe { enum_hardware(adapter, &[MFVideoFormat_H265, MFVideoFormat_HEVC]) }.unwrap_or_default();
    let av1 = unsafe { enum_hardware(adapter, &[MFVideoFormat_AV1]) }.unwrap_or_default();
    let idx = codec_index(codec);
    let encoders = [h264, hevc, av1];
    let result = encoders[idx].clone();
    listed.push(Listed { adapter, encoders, _media: media });
    Ok(result)
}

unsafe fn enum_hardware(adapter: LUID, subtypes: &[GUID]) -> Result<Vec<IMFActivate>> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.expect("MFCreateAttributes returned nothing");
        let luid = std::slice::from_raw_parts((&raw const adapter).cast::<u8>(), size_of_val(&adapter));
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid)?;
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for subtype in subtypes {
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: *subtype };
            let mut array = std::ptr::null_mut();
            let mut count = 0;
            let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
            if MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &attributes, &mut array, &mut count).is_ok() {
                for act in take_activates(array, count) {
                    let name = string_attribute(&act, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_default();
                    if !seen.contains(&name) {
                        seen.push(name);
                        out.push(act);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Probes all non-software GPUs and native/MF backends once at startup in the background,
/// caching capabilities and monitor mappings for 0 ms in-memory Settings queries.
pub fn probe_encoders_early(monitor_handle: Option<isize>, on_ready: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("list-encoders".into()).spawn(move || {
        super::sys::init_com();
        let (adapters, monitors) = unsafe { discover_all_adapters() };
        if adapters.is_empty()
            && let Some(luid) = monitor_handle
                .and_then(|m| unsafe { adapter_luid_for_monitor(m) })
                .or_else(|| unsafe { default_adapter_luid() })
        {
            let _ = hardware_encoders_of(luid, VideoCodec::H264);
        }
        *PROBE_CACHE.lock().unwrap() = Some(ProbeCache { adapters, monitors });
        on_ready();
    });
}

unsafe fn create_probe_device(adapter: &IDXGIAdapter) -> Option<ID3D11Device> {
    for extra in [D3D11_CREATE_DEVICE_VIDEO_SUPPORT, Default::default()] {
        let mut device = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | extra;
        if unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .is_ok()
        {
            return device;
        }
    }
    None
}

unsafe fn discover_all_adapters() -> (Vec<AdapterCapabilities>, Vec<(isize, (i32, u32))>) {
    let mut adapters = Vec::new();
    let mut monitors = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return (adapters, monitors);
    };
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
        let luid = luid_key(desc.AdapterLuid);
        let mut has_output = false;
        for j in 0..16u32 {
            let Ok(output) = (unsafe { adapter.EnumOutputs(j) }) else {
                break;
            };
            has_output = true;
            if let Ok(odesc) = unsafe { output.GetDesc() } {
                monitors.push((odesc.Monitor.0 as isize, luid));
            }
        }
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let vendor = GpuVendor::from_vendor_id(desc.VendorId);

        let _ = hardware_encoders_of(desc.AdapterLuid, VideoCodec::H264);
        let mf = {
            let listed = LISTED.lock().unwrap();
            listed
                .iter()
                .find(|l| l.adapter == desc.AdapterLuid)
                .map(|l| CodecSupport {
                    h264: true,
                    hevc: !l.encoders[1].is_empty(),
                    av1: !l.encoders[2].is_empty(),
                })
                .unwrap_or_default()
        };

        let base_adapter: Option<IDXGIAdapter> = adapter.cast().ok();
        let device = base_adapter.as_ref().and_then(|a| unsafe { create_probe_device(a) });
        let nvenc = if vendor == GpuVendor::Nvidia {
            device.as_ref().and_then(nvenc::probe_adapter)
        } else {
            None
        };
        let amf = if vendor == GpuVendor::Amd {
            device.as_ref().and_then(amf::probe_adapter)
        } else {
            None
        };
        let qsv = if vendor == GpuVendor::Intel {
            device.as_ref().and_then(qsv::QsvEncoder::probe_adapter)
        } else {
            None
        };

        adapters.push(AdapterCapabilities {
            luid,
            vendor,
            name,
            is_display_adapter: has_output,
            dedicated_vram: desc.DedicatedVideoMemory,
            nvenc,
            amf,
            qsv,
            mf,
        });
    }
    (adapters, monitors)
}

unsafe fn default_adapter_luid() -> Option<LUID> {
    unsafe {
        let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        let desc = factory.EnumAdapters1(0).ok()?.GetDesc1().ok()?;
        Some(desc.AdapterLuid)
    }
}

unsafe fn adapter_luid_for_monitor(monitor: isize) -> Option<LUID> {
    unsafe {
        let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            for j in 0.. {
                let Ok(output) = adapter.EnumOutputs(j) else { break };
                if let Ok(desc) = output.GetDesc()
                    && desc.Monitor.0 as isize == monitor
                {
                    return adapter.GetDesc1().ok().map(|d| d.AdapterLuid);
                }
            }
        }
        None
    }
}

unsafe fn software_encoders_h264() -> Result<Vec<IMFActivate>> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut array = std::ptr::null_mut();
        let mut count = 0;
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut array, &mut count)?;
        Ok(take_activates(array, count))
    }
}

unsafe fn take_activates(array: *mut Option<IMFActivate>, count: u32) -> Vec<IMFActivate> {
    if array.is_null() {
        return Vec::new();
    }
    let list = unsafe { std::slice::from_raw_parts_mut(array, count as usize) }.iter_mut().filter_map(Option::take).collect();
    unsafe { CoTaskMemFree(Some(array as *const _)) };
    list
}

fn string_attribute(activate: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let mut value = windows::core::PWSTR::null();
        let mut len = 0;
        activate.GetAllocatedString(key, &mut value, &mut len).ok()?;
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.0 as *const _));
        text
    }
}

enum Pulled {
    Packet(Packet),
    NeedInput,
    FormatChanged,
}

/// One `ProcessOutput` call.
unsafe fn pull(mft: &IMFTransform, provides_samples: bool) -> Result<Pulled> {
    unsafe {
        let sample = if provides_samples {
            None
        } else {
            let size = mft.GetOutputStreamInfo(0)?.cbSize.max(1);
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(size)?)?;
            Some(sample)
        };
        let mut output = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        let result = mft.ProcessOutput(0, &mut output, &mut status);
        let sample = ManuallyDrop::take(&mut output[0].pSample);
        drop(ManuallyDrop::take(&mut output[0].pEvents));
        match result {
            Ok(()) => match sample {
                Some(sample) => Ok(Pulled::Packet(to_packet(&sample)?)),
                None => Ok(Pulled::NeedInput),
            },
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Pulled::NeedInput),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let format = mft.GetOutputAvailableType(0, 0)?;
                mft.SetOutputType(0, &format, 0)?;
                Ok(Pulled::FormatChanged)
            }
            Err(e) => Err(e),
        }
    }
}

fn to_packet(sample: &IMFSample) -> Result<Packet> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let bytes = std::slice::from_raw_parts(data, len as usize).into();
        buffer.Unlock()?;
        Ok(Packet {
            data: bytes,
            time: sample.GetSampleTime()?,
            duration: sample.GetSampleDuration().unwrap_or(0),
            key: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
        })
    }
}

// ------------------------------------------------------------------ AAC

/// Windows AAC encoder (48 kHz stereo 16-bit PCM in, 192 kbit/s AAC-LC out).
pub struct Aac {
    mft: IMFTransform,
    frames: u64,
    _activated: Activated,
}

impl Aac {
    pub fn new() -> Result<Self> {
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_PCM };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
            let mut array = std::ptr::null_mut();
            let mut count = 0;
            let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
            MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, flags, Some(&input), Some(&output), &mut array, &mut count)?;
            let activate = take_activates(array, count).into_iter().next();
            let activate = activate.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            let mft: IMFTransform = activate.ActivateObject()?;
            let activated = Activated(activate);

            let audio = |subtype: &GUID| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
                Ok(t)
            };
            let aac = audio(&MFAudioFormat_AAC)?;
            aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000 / 8)?;
            aac.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            mft.SetOutputType(0, &aac, 0)?;
            let pcm = audio(&MFAudioFormat_PCM)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, AUDIO_CHANNELS * 2)?;
            pcm.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_RATE * AUDIO_CHANNELS * 2)?;
            mft.SetInputType(0, &pcm, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { mft, frames: 0, _activated: activated })
        }
    }

    /// Encodes interleaved 16-bit PCM with timestamps computed from cumulative sample count.
    pub fn encode(&mut self, pcm: &[u8]) -> Result<Vec<Packet>> {
        let frames = pcm.len() as u64 / (AUDIO_CHANNELS as u64 * 2);
        unsafe {
            // Buffer length matches `pcm.len()` exactly so the entire slice is copied.
            let length = u32::try_from(pcm.len()).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
            let buffer = MFCreateMemoryBuffer(length)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), data, pcm.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.frames as i64 * TICKS_PER_SECOND / AUDIO_RATE as i64)?;
            sample.SetSampleDuration(frames as i64 * TICKS_PER_SECOND / AUDIO_RATE as i64)?;
            self.frames += frames;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.collect()
    }

    /// The audio still inside the encoder.
    pub fn drain(&mut self) -> Result<Vec<Packet>> {
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)? };
        self.collect()
    }

    fn collect(&mut self) -> Result<Vec<Packet>> {
        let mut packets = Vec::new();
        loop {
            match unsafe { pull(&self.mft, false)? } {
                Pulled::Packet(packet) => packets.push(Packet { key: true, ..packet }),
                Pulled::FormatChanged => {}
                Pulled::NeedInput => return Ok(packets),
            }
        }
    }

    pub fn output_type(&self) -> Result<IMFMediaType> {
        unsafe { self.mft.GetOutputCurrentType(0) }
    }
}

// ------------------------------------------------------------------ MP4

/// Writes already encoded packets into an MP4 file. Times are shifted so the file starts at
/// `start` (a video keyframe). H.264 recordings start fragmented for crash safety and convert to
/// regular MP4 on finish, while HEVC and AV1 write standard MP4 directly.
pub struct Mp4 {
    writer: IMFSinkWriter,
    path: std::path::PathBuf,
    video_stream: u32,
    audio_streams: Vec<u32>,
    fragmented: bool,
    start: i64,
    _media: Media,
}

impl Mp4 {
    pub fn create(path: &Path, video: &IMFMediaType, audio: &[IMFMediaType], start: i64) -> Result<Self> {
        let is_h264 = unsafe { video.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|g| g == MFVideoFormat_H264);
        if is_h264 {
            if let Ok(mp4) = Self::open(path, video, audio, start, &MFTranscodeContainerType_FMPEG4, true) {
                return Ok(mp4);
            }
        }
        Self::open(path, video, audio, start, &MFTranscodeContainerType_MPEG4, false)
    }

    /// Creates a non-fragmented MP4 directly for complete in-RAM replay clips, skipping
    /// `mp4::defragment` and `sync_data()`.
    pub fn create_replay(path: &Path, video: &IMFMediaType, audio: &[IMFMediaType], start: i64) -> Result<Self> {
        Self::open(path, video, audio, start, &MFTranscodeContainerType_MPEG4, false)
    }

    fn open(
        path: &Path,
        video: &IMFMediaType,
        audio: &[IMFMediaType],
        start: i64,
        container: &GUID,
        fragmented: bool,
    ) -> Result<Self> {
        match Self::open_with_video(path, video, audio, start, container, fragmented) {
            Ok(mp4) => Ok(mp4),
            Err(err) => {
                if let Some(fallback) = av1_raw_obu_fallback_type(video)
                    && let Ok(mp4) = Self::open_with_video(path, &fallback, audio, start, container, fragmented)
                {
                    return Ok(mp4);
                }
                Err(err)
            }
        }
    }

    fn open_with_video(
        path: &Path,
        video: &IMFMediaType,
        audio: &[IMFMediaType],
        start: i64,
        container: &GUID,
        fragmented: bool,
    ) -> Result<Self> {
        let media = Media::start()?;
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let attributes = attributes.expect("MFCreateAttributes returned nothing");
            attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, container)?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0)?;
            attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let path = std::path::absolute(path).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)?;
            // Input and output media types match because the sink writer only muxes encoded packets.
            let video_stream = writer.AddStream(video)?;
            writer.SetInputMediaType(video_stream, video, None)?;
            let mut audio_streams = Vec::with_capacity(audio.len());
            for fmt in audio {
                let s = writer.AddStream(fmt)?;
                writer.SetInputMediaType(s, fmt, None)?;
                audio_streams.push(s);
            }
            writer.BeginWriting()?;
            Ok(Self { writer, path, video_stream, audio_streams, fragmented, start, _media: media })
        }
    }

    /// Writes a packet, skipping audio from before the file's start time.
    pub fn write(&self, stream: Stream, packet: &Packet) -> Result<()> {
        let time = packet.time - self.start;
        if time < 0 {
            return Ok(());
        }
        let stream_index = match stream {
            Stream::Video => self.video_stream,
            Stream::Audio(i) => match self.audio_streams.get(i) {
                Some(&s) => s,
                None => return Ok(()),
            },
        };
        unsafe {
            let length = u32::try_from(packet.data.len()).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
            let buffer = MFCreateMemoryBuffer(length)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(packet.data.as_ptr(), data, packet.data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(packet.duration)?;
            if packet.key {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            self.writer.WriteSample(stream_index, &sample)
        }
    }

    pub fn finish(self) -> Result<()> {
        unsafe { self.writer.Finalize() }?;
        if !self.fragmented {
            return Ok(());
        }
        // The writer lets the file go before it is opened again to be converted. If converting
        // fails the file stays fragmented, which still plays.
        let path = self.path.clone();
        drop(self);
        let _ = crate::mp4::defragment(&path);
        Ok(())
    }

    /// Finalizes a regular non-fragmented replay MP4 in one pass without `defragment` or `sync_data()`.
    pub fn finish_replay(self) -> Result<()> {
        unsafe { self.writer.Finalize() }
    }
}

/// Older `mfmp4srcsnk.dll` builds expect the raw sequence header OBU instead of an `av1C` box
/// in `MF_MT_MPEG_SEQUENCE_HEADER`.
fn av1_raw_obu_fallback_type(video: &IMFMediaType) -> Option<IMFMediaType> {
    unsafe {
        if video.GetGUID(&MF_MT_SUBTYPE).ok()? != MFVideoFormat_AV1 {
            return None;
        }
        let len = video.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()? as usize;
        if len <= 4 {
            return None;
        }
        let mut blob = vec![0u8; len];
        video.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None).ok()?;
        if blob[0] != 0x81 {
            return None;
        }
        let fallback = MFCreateMediaType().ok()?;
        video.CopyAllItems(&fallback).ok()?;
        fallback.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &blob[4..]).ok()?;
        Some(fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::{DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, IDXGIAdapter3};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    /// A hardware D3D11 device and a BGRA canvas with its converter, or `None` without a GPU
    /// video processor (a CI runner, for one).
    unsafe fn gpu(size: (u32, u32)) -> Option<(ID3D11Device, Converter)> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let mut device = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None)
                .ok()?;
            let device = device?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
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
            device.CreateTexture2D(&desc, None, Some(&mut canvas)).ok()?;
            match Converter::new(&device, &canvas?, size, size, 1, false) {
                Ok(converter) => Some((device, converter)),
                Err(e) => {
                    eprintln!("skipped, no GPU video processor: {e}");
                    None
                }
            }
        }
    }

    /// Encodes `frames` frames of the canvas, drains the encoder, and returns the packets.
    fn encode(encoder: &mut VideoEncoder, converter: &Converter, frames: i64, fps: i64) -> Vec<Packet> {
        encoder.bind_textures(&converter.textures()).unwrap();
        let (mut sent, mut packets) = (0, Vec::new());
        loop {
            match encoder.next_event().unwrap() {
                VideoEvent::NeedInput if sent < frames => {
                    converter.convert(0).unwrap();
                    encoder.push_slot(0, converter.texture(0), sent * TICKS_PER_SECOND / fps, TICKS_PER_SECOND / fps).unwrap();
                    sent += 1;
                }
                VideoEvent::NeedInput => encoder.drain().unwrap(),
                VideoEvent::HaveOutput => packets.extend(encoder.pull().unwrap()),
                VideoEvent::Drained => return packets,
                VideoEvent::Other => {}
            }
        }
    }

    #[test]
    fn qp_scaling_and_packing_stay_within_bounds() {
        assert_eq!(scale_qp(1, 0, 51), 0);
        assert_eq!(scale_qp(51, 0, 51), 51);
        assert_eq!(scale_qp(26, 0, 51), 25);
        assert_eq!(scale_qp(1, 0, 255), 0);
        assert_eq!(scale_qp(51, 0, 255), 255);
        assert_eq!(pack_frame_type_qp(22), 22 | (22 << 16) | (22 << 32));
        assert_eq!(pack_frame_type_qp(22) >> 48, 0);
    }

    /// Verifies that the software H.264 fallback encodes when hardware encoders are unavailable.
    /// Skipped on systems without a GPU video processor (such as CI runners).
    #[test]
    fn software_encoder_encodes_the_canvas() {
        const SIZE: (u32, u32) = (320, 180);
        const FRAMES: i64 = 10;
        unsafe {
            let media = Media::start().unwrap();
            let Some((device, converter)) = gpu(SIZE) else { return };
            let activate = software_encoders_h264().unwrap().into_iter().next().expect("no software H.264 encoder");
            let rc = RateControl::Vbr { bitrate_bps: 1_000_000 };
            let mut h264 = VideoEncoder::open(&device, &activate, false, VideoCodec::H264, SIZE, 30, rc, 2, EncoderPreset::Balanced).unwrap();
            let packets = encode(&mut h264, &converter, FRAMES, 30);
            assert_eq!(packets.len(), FRAMES as usize);
            assert!(packets[0].key);
            assert!(h264.output_type().is_ok());

            let out_type = h264.output_type().unwrap();
            let aac = Aac::new().unwrap();
            let aac_type = aac.output_type().unwrap();
            let mut aac = aac;
            let silence = vec![0u8; 48_000 / 10 * 4];
            let mut apackets = aac.encode(&silence).unwrap();
            apackets.extend(aac.drain().unwrap());
            let offset = 5 * TICKS_PER_SECOND;

            let replay_path = std::env::temp_dir().join(format!("slimframes-mpeg4-{}.mp4", std::process::id()));
            let mp4 = Mp4::create_replay(&replay_path, &out_type, &[aac_type], offset).unwrap();
            let mut vpackets: Vec<_> = packets.into_iter().enumerate().map(|(i, mut p)| {
                p.time += offset;
                if i == 2 { p.duration *= 3; }
                (Stream::Video, p)
            }).collect();
            for i in 3..vpackets.len() {
                vpackets[i].1.time += 2 * TICKS_PER_SECOND / 30;
            }
            let mut all: Vec<(Stream, Packet)> = vpackets;
            all.extend(apackets.into_iter().map(|mut p| { p.time += offset; (Stream::Audio(0), p) }));
            all.sort_by_key(|(_, p)| p.time);
            for (stream, p) in all {
                mp4.write(stream, &p).unwrap();
            }
            mp4.finish_replay().unwrap();
            let bytes = std::fs::read(&replay_path).unwrap();
            let _ = std::fs::remove_file(&replay_path);
            assert!(bytes.windows(4).any(|w| w == b"moov"), "replay MP4 missing moov");
            assert!(!bytes.windows(4).any(|w| w == b"moof"), "replay MP4 should not be fragmented");
            assert!(bytes.windows(4).any(|w| w == b"mp4a"), "replay MP4 missing audio track");
            if let Some(pos) = bytes.windows(4).position(|w| w == b"stts") {
                let cnt = u32::from_be_bytes(bytes[pos + 8..pos + 12].try_into().unwrap());
                let entries: Vec<(u32, u32)> = (0..cnt as usize)
                    .map(|i| {
                        let b = &bytes[pos + 12 + i * 8..];
                        (u32::from_be_bytes(b[0..4].try_into().unwrap()), u32::from_be_bytes(b[4..8].try_into().unwrap()))
                    })
                    .collect();
                assert!(entries.len() >= 2, "expected variable stts duration preserved: {entries:?}");
            }

            drop((h264, converter, media));
        }
    }

    /// Verifies that Media Foundation SinkWriter accepts 3 AAC audio tracks in both FMPEG4 and MPEG4.
    #[test]
    fn sink_writer_accepts_three_audio_tracks() {
        const SIZE: (u32, u32) = (320, 180);
        unsafe {
            let _media = Media::start().unwrap();
            let Some((device, converter)) = gpu(SIZE) else { return };
            let activate = software_encoders_h264().unwrap().into_iter().next().expect("no software H.264 encoder");
            let rc = RateControl::Vbr { bitrate_bps: 1_000_000 };
            let mut h264 = VideoEncoder::open(&device, &activate, false, VideoCodec::H264, SIZE, 30, rc, 2, EncoderPreset::Balanced).unwrap();
            let packets = encode(&mut h264, &converter, 5, 30);
            let out_type = h264.output_type().unwrap();
            let mut aacs = [Aac::new().unwrap(), Aac::new().unwrap(), Aac::new().unwrap()];
            let audio_types = [
                aacs[0].output_type().unwrap(),
                aacs[1].output_type().unwrap(),
                aacs[2].output_type().unwrap(),
            ];
            let silence = vec![0u8; 48_000 / 10 * 4];
            let apackets: Vec<Vec<Packet>> = aacs
                .iter_mut()
                .map(|a| {
                    let mut p = a.encode(&silence).unwrap();
                    p.extend(a.drain().unwrap());
                    p
                })
                .collect();

            for fragmented in [true, false] {
                let path = std::env::temp_dir().join(format!("slimframes-3audio-{fragmented}-{}.mp4", std::process::id()));
                let mp4 = if fragmented {
                    Mp4::create(&path, &out_type, &audio_types, 0).unwrap()
                } else {
                    Mp4::create_replay(&path, &out_type, &audio_types, 0).unwrap()
                };
                for p in &packets {
                    mp4.write(Stream::Video, p).unwrap();
                }
                for (t, list) in apackets.iter().enumerate() {
                    for p in list {
                        mp4.write(Stream::Audio(t), p).unwrap();
                    }
                }
                if fragmented {
                    mp4.finish().unwrap();
                } else {
                    mp4.finish_replay().unwrap();
                }
                let bytes = std::fs::read(&path).unwrap();
                let _ = std::fs::remove_file(&path);
                let last_moov = bytes.windows(4).rposition(|w| w == b"moov").expect("missing moov");
                let audio_entries = bytes[last_moov..].windows(4).filter(|w| *w == b"mp4a").count();
                assert_eq!(audio_entries, 3, "fragmented={fragmented} expected 3 mp4a tracks in moov, got {audio_entries}");
            }
        }
    }

    /// GPU memory this process uses, local and shared, in bytes.
    unsafe fn gpu_memory(device: &ID3D11Device) -> u64 {
        unsafe {
            let adapter: IDXGIAdapter3 = device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap().cast().unwrap();
            [DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL]
                .iter()
                .map(|&group| {
                    let mut info = Default::default();
                    adapter.QueryVideoMemoryInfo(0, group, &mut info).unwrap();
                    info.CurrentUsage
                })
                .sum()
        }
    }

    /// Verifies that hardware encoders release the D3D device and its textures on drop.
    /// Requires a GPU with a hardware H.264 encoder (`cargo test --release -- --ignored`).
    #[test]
    #[ignore]
    fn hardware_encoders_give_their_memory_back() {
        const SIZE: (u32, u32) = (1920, 1080);
        unsafe {
            let media = Media::start().unwrap();
            // Probe device used only for memory queries while recording devices come and go.
            let Some((probe, _)) = gpu((64, 64)) else { return };
            let mut used = Vec::new();
            for _ in 0..5 {
                let (device, converter) = gpu(SIZE).unwrap();
                let Some(activate) = hardware_encoders(&device, VideoCodec::H264).unwrap_or_default().into_iter().next() else {
                    eprintln!("skipped, no hardware H.264 encoder");
                    return;
                };
                let rc = RateControl::Vbr { bitrate_bps: 12_000_000 };
                let mut h264 = VideoEncoder::open(&device, &activate, true, VideoCodec::H264, SIZE, 60, rc, 2, EncoderPreset::Balanced).unwrap();
                let aac = Aac::new().unwrap();
                assert_eq!(encode(&mut h264, &converter, 30, 60).len(), 30);
                drop((h264, aac, converter, activate, device));
                used.push(gpu_memory(&probe));
            }
            let grown = used[4].saturating_sub(used[0]) as f64 / (1 << 20) as f64;
            assert!(grown < 10.0, "GPU memory grew {grown:.0} MB over four more recordings: {used:?}");
            drop(media);
        }
    }

    #[test]
    fn av1_codec_config_parses_sequence_header_obu() {
        // Minimal Main 4:2:0 8-bit 64x64 BT.709 sequence header OBU with size field.
        // Byte 2 of av1C packs chroma_sample_position = 1 (0x0D) from the OBU's color_config.
        let seq_obu: [u8; 14] = [
            0x0A, 0x0C, 0x00, 0x00, 0x00, 0x02, 0xAF, 0xE0, 0x00, 0x18, 0x04, 0x08, 0x08, 0x20,
        ];
        let mut bitstream = vec![0x12, 0x00]; // OBU_TEMPORAL_DELIMITER
        bitstream.extend_from_slice(&seq_obu);
        bitstream.extend_from_slice(&[0x32, 0x02, 0x00, 0x00]); // OBU_FRAME placeholder
        let av1c = build_av1_codec_config_from_obu(&bitstream).expect("valid av1C");
        assert_eq!(&av1c[..4], &[0x81, 0x00, 0x0D, 0x00]);
        assert_eq!(&av1c[4..], &seq_obu);

        // Minimal sRGB (cp=1, tc=13, mc=0) sequence header OBU without color_range bit (4:4:4).
        let srgb_seq_obu: [u8; 14] = [
            0x0A, 0x0C, 0x00, 0x00, 0x00, 0x02, 0xAF, 0xE0, 0x00, 0x18, 0x20, 0x21, 0xA0, 0x10,
        ];
        let srgb_av1c = build_av1_codec_config_from_obu(&srgb_seq_obu).expect("valid sRGB av1C");
        assert_eq!(&srgb_av1c[..4], &[0x81, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn sink_writer_muxes_av1_with_sequence_header() {
        let _media = Media::start().unwrap();
        let seq_obu: [u8; 14] = [
            0x0A, 0x0C, 0x00, 0x00, 0x00, 0x02, 0xAF, 0xE0, 0x00, 0x18, 0x04, 0x08, 0x08, 0x20,
        ];
        let av1c = build_av1_codec_config_from_obu(&seq_obu).expect("valid av1C");
        let mut keyframe = vec![0x12, 0x00];
        keyframe.extend_from_slice(&seq_obu);
        keyframe.extend_from_slice(&[0x32, 0x04, 0x10, 0x00, 0x00, 0x00]);
        let packet = Packet {
            data: keyframe.into(),
            time: 0,
            duration: TICKS_PER_SECOND / 30,
            key: true,
        };

        let mut passed_with = None;
        for (label, blob) in [("av1c", av1c.as_slice()), ("raw_obu", seq_obu.as_slice()), ("empty", &[][..])] {
            let path = std::env::temp_dir().join(format!("slimframes-av1-{label}-{}.mp4", std::process::id()));
            let Ok(out_type) = build_encoded_video_type(
                VideoCodec::AV1,
                (64, 64),
                30,
                1_000_000,
                Some(default_mpeg2_profile(VideoCodec::AV1)),
                blob,
            ) else {
                continue;
            };
            if let Ok(mp4) = Mp4::create_replay(&path, &out_type, &[], 0)
                && mp4.write(Stream::Video, &packet).is_ok()
                && mp4.finish_replay().is_ok()
            {
                let bytes = std::fs::read(&path).unwrap_or_default();
                let _ = std::fs::remove_file(&path);
                if bytes.windows(4).any(|w| w == b"av01") && bytes.windows(4).any(|w| w == b"av1C") {
                    passed_with = Some(label);
                    break;
                }
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        eprintln!("IMFSinkWriter AV1 muxing accepted: {passed_with:?}");
        assert!(
            matches!(passed_with, Some("av1c" | "raw_obu")),
            "expected av1C or raw sequence OBU in MF_MT_MPEG_SEQUENCE_HEADER to mux cleanly, got {passed_with:?}"
        );

        let fallback_path = std::env::temp_dir().join(format!("slimframes-av1-fallback-{}.mp4", std::process::id()));
        let out_type = build_encoded_video_type(
            VideoCodec::AV1,
            (64, 64),
            30,
            1_000_000,
            Some(default_mpeg2_profile(VideoCodec::AV1)),
            &av1c,
        )
        .unwrap();
        let mp4 = Mp4::create_replay(&fallback_path, &out_type, &[], 0).expect("Mp4 opens AV1 with av1C or raw OBU fallback");
        mp4.write(Stream::Video, &packet).unwrap();
        mp4.finish_replay().unwrap();
        let bytes = std::fs::read(&fallback_path).unwrap_or_default();
        let _ = std::fs::remove_file(&fallback_path);
        assert!(bytes.windows(4).any(|w| w == b"av01") && bytes.windows(4).any(|w| w == b"av1C"));
    }

    #[test]
    fn probe_resolver_routes_hybrid_laptop_and_isolates_per_backend_failures() {
        let igpu = AdapterCapabilities {
            luid: (0, 100),
            vendor: GpuVendor::Intel,
            name: String::from("Intel UHD Graphics 630"),
            is_display_adapter: true,
            dedicated_vram: 128 * 1024 * 1024,
            nvenc: None,
            amf: None,
            qsv: Some(CodecSupport { h264: true, hevc: true, av1: false }),
            mf: CodecSupport { h264: true, hevc: true, av1: false },
        };
        let dgpu = AdapterCapabilities {
            luid: (0, 200),
            vendor: GpuVendor::Nvidia,
            name: String::from("NVIDIA GeForce RTX 4070"),
            is_display_adapter: false,
            dedicated_vram: 8 * 1024 * 1024 * 1024,
            nvenc: Some(CodecSupport { h264: true, hevc: true, av1: true }),
            amf: None,
            qsv: None,
            mf: CodecSupport { h264: true, hevc: true, av1: true },
        };
        let adapters = [igpu, dgpu];

        let auto_h264 = resolve_probe_report(&adapters, &[], Some((0, 100)), EncoderBackend::Auto, GpuPreference::Auto, VideoCodec::H264, true);
        assert!(auto_h264.ready);
        assert!(auto_h264.has_multi_gpu);
        assert_eq!(auto_h264.active_vendor, GpuVendor::Intel);
        assert_eq!(auto_h264.active_backend, EncoderBackendKind::Qsv);
        assert!(auto_h264.codecs.av1, "Auto must expose dGPU AV1 as selectable in UI/Tray");

        let auto_av1 = resolve_probe_report(&adapters, &[], Some((0, 100)), EncoderBackend::Auto, GpuPreference::Auto, VideoCodec::AV1, true);
        assert_eq!(auto_av1.active_vendor, GpuVendor::Nvidia);
        assert_eq!(auto_av1.active_backend, EncoderBackendKind::Nvenc);
        assert!(auto_av1.codecs.av1);

        let dedicated = resolve_probe_report(&adapters, &[], Some((0, 100)), EncoderBackend::Auto, GpuPreference::Dedicated, VideoCodec::H264, true);
        assert_eq!(dedicated.active_vendor, GpuVendor::Nvidia);
        assert_eq!(dedicated.active_backend, EncoderBackendKind::Nvenc);

        let failed = vec![((0, 200), EncoderBackendKind::Nvenc, VideoCodec::HEVC)];
        let dgpu_mf_hevc = resolve_probe_report(&adapters, &failed, Some((0, 100)), EncoderBackend::Auto, GpuPreference::Dedicated, VideoCodec::HEVC, true);
        assert_eq!(dgpu_mf_hevc.active_backend, EncoderBackendKind::Mf);
        assert!(dgpu_mf_hevc.codecs.hevc);

        let igpu_hevc = resolve_probe_report(&adapters, &failed, Some((0, 100)), EncoderBackend::Auto, GpuPreference::Display, VideoCodec::HEVC, true);
        assert_eq!(igpu_hevc.active_backend, EncoderBackendKind::Qsv);
        assert!(igpu_hevc.codecs.hevc);
    }
}
