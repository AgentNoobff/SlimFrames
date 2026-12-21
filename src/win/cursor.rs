//! D3D11 cached cursor overlay. Rasterizes each distinct `HCURSOR` once on the CPU via
//! dual-background `DrawIconEx` to recover exact alpha and blend onto the GPU canvas.

use std::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_POINT,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
    D3D11_BUFFER_DESC, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetObjectW, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DrawIconEx, GetIconInfo, GetSystemMetrics, HCURSOR, HICON, ICONINFO, SM_CXCURSOR,
    SM_CYCURSOR,
};
use windows::core::Result;

const CURSOR_VS_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cursor_vs.dxbc"));
const CURSOR_PS_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cursor_ps.dxbc"));
const MAX_CURSOR_DIM: u32 = 256;

/// Visible mouse pointer sample in source-frame coordinates (hotspot already subtracted).
#[derive(Clone, Copy, Debug)]
pub struct CursorSample {
    pub source_size: (u32, u32),
    pub cursor: isize,
    pub x: i32,
    pub y: i32,
}

/// GPU resources to draw the mouse cursor onto `canvas.target` using precompiled DXBC shaders.
pub struct CursorOverlay {
    device: ID3D11Device,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    blend: ID3D11BlendState,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    cached_handle: isize,
    size: (u32, u32),
    texture_size: (u32, u32),
    texture: Option<ID3D11Texture2D>,
    srv: Option<ID3D11ShaderResourceView>,
    visible: bool,
}

impl CursorOverlay {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(CURSOR_VS_DXBC, None, Some(&mut vs))?;
            let vs = vs.expect("CreateVertexShader returned no shader");

            let mut ps = None;
            device.CreatePixelShader(CURSOR_PS_DXBC, None, Some(&mut ps))?;
            let ps = ps.expect("CreatePixelShader returned no shader");

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cb = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cb))?;
            let cb = cb.expect("CreateBuffer returned no constant buffer");

            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend))?;
            let blend = blend.expect("CreateBlendState returned no state");

            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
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
                blend,
                sampler,
                rasterizer,
                cached_handle: 0,
                size: (0, 0),
                texture_size: (0, 0),
                texture: None,
                srv: None,
                visible: false,
            })
        }
    }

    /// Draws `sample` onto `target` (of size `canvas_size`), placed at `(x, y)` with `(scale_x, scale_y)`.
    pub fn draw(
        &mut self,
        context: &ID3D11DeviceContext,
        target: &ID3D11RenderTargetView,
        canvas_size: (u32, u32),
        sample: CursorSample,
        x: f32,
        y: f32,
        scale: (f32, f32),
    ) -> Result<()> {
        if sample.cursor != self.cached_handle {
            self.update_cursor(context, sample.cursor)?;
        }
        if !self.visible {
            return Ok(());
        }
        let Some(srv) = self.srv.clone() else { return Ok(()) };
        let (cw, ch) = (canvas_size.0.max(1) as f32, canvas_size.1.max(1) as f32);
        let draw_w = self.size.0 as f32 * scale.0;
        let draw_h = self.size.1 as f32 * scale.1;
        if x >= cw || y >= ch || x + draw_w <= 0.0 || y + draw_h <= 0.0 {
            return Ok(());
        }

        let ndc = [
            (x / cw) * 2.0 - 1.0,
            1.0 - (y / ch) * 2.0,
            (draw_w / cw) * 2.0,
            -(draw_h / ch) * 2.0,
        ];

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(ndc.as_ptr(), mapped.pData.cast::<f32>(), 4);
            context.Unmap(&self.cb, 0);

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: cw,
                Height: ch,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let targets = [Some(target.clone())];
            let cbs = [Some(self.cb.clone())];
            let srvs = [Some(srv)];
            let samplers = [Some(self.sampler.clone())];

            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vs, None);
            context.VSSetConstantBuffers(0, Some(&cbs));
            context.RSSetState(&self.rasterizer);
            context.RSSetViewports(Some(std::slice::from_ref(&viewport)));
            context.PSSetShader(&self.ps, None);
            context.PSSetShaderResources(0, Some(&srvs));
            context.PSSetSamplers(0, Some(&samplers));
            context.OMSetRenderTargets(Some(&targets), None);
            context.OMSetBlendState(&self.blend, None, 0xffff_ffff);
            context.Draw(4, 0);

            // Unbind target and SRV immediately so the GPU VideoProcessor can read `canvas`.
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }

    fn update_cursor(&mut self, context: &ID3D11DeviceContext, cursor: isize) -> Result<()> {
        self.cached_handle = cursor;
        let Some((w, h, bgra)) = rasterize_cursor(HCURSOR(cursor as *mut _)) else {
            self.visible = false;
            return Ok(());
        };
        if self.texture.is_none() || self.texture_size != (w, h) {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
            let texture = texture.expect("CreateTexture2D returned no cursor texture");
            let mut srv = None;
            unsafe { self.device.CreateShaderResourceView(&texture, None, Some(&mut srv))? };
            self.texture = Some(texture);
            self.srv = srv;
            self.texture_size = (w, h);
        }
        if let Some(tex) = &self.texture {
            unsafe { context.UpdateSubresource(tex, 0, None, bgra.as_ptr().cast(), w * 4, 0) };
        }
        self.size = (w, h);
        self.visible = true;
        Ok(())
    }
}

/// Queries actual DPI-scaled dimensions of `icon` from its color or monochrome mask bitmap.
fn icon_dimensions(icon: &ICONINFO) -> (u32, u32) {
    unsafe {
        let mut bm = BITMAP::default();
        if !icon.hbmColor.is_invalid()
            && GetObjectW(icon.hbmColor.into(), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) > 0
        {
            return (
                (bm.bmWidth.max(1) as u32).min(MAX_CURSOR_DIM),
                (bm.bmHeight.abs().max(1) as u32).min(MAX_CURSOR_DIM),
            );
        }
        if !icon.hbmMask.is_invalid()
            && GetObjectW(icon.hbmMask.into(), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) > 0
        {
            return (
                (bm.bmWidth.max(1) as u32).min(MAX_CURSOR_DIM),
                ((bm.bmHeight.abs() / 2).max(1) as u32).min(MAX_CURSOR_DIM),
            );
        }
        let w = (GetSystemMetrics(SM_CXCURSOR).max(1) as u32).min(MAX_CURSOR_DIM);
        let h = (GetSystemMetrics(SM_CYCURSOR).max(1) as u32).min(MAX_CURSOR_DIM);
        (w, h)
    }
}

/// Renders `hcursor` once onto black (`c0`) and white (`c1`) 32-bit DIBs to recover exact
/// premultiplied BGRA alpha and safely handle XOR pixels (e.g. text I-beam / crosshairs).
fn rasterize_cursor(hcursor: HCURSOR) -> Option<(u32, u32, Vec<u8>)> {
    if hcursor.is_invalid() {
        return None;
    }
    rasterize_icon(HICON(hcursor.0), None)
}

/// Renders `hicon` onto black and white 32-bit DIBs to recover exact premultiplied BGRA alpha.
pub(crate) fn rasterize_icon(hicon: HICON, target_size: Option<(u32, u32)>) -> Option<(u32, u32, Vec<u8>)> {
    if hicon.is_invalid() {
        return None;
    }
    let (w, h) = match target_size {
        Some((w, h)) => (w.clamp(1, MAX_CURSOR_DIM), h.clamp(1, MAX_CURSOR_DIM)),
        None => {
            let mut icon = ICONINFO::default();
            unsafe { GetIconInfo(hicon, &mut icon) }.ok()?;
            let dims = icon_dimensions(&icon);
            unsafe {
                if !icon.hbmMask.is_invalid() {
                    let _ = DeleteObject(icon.hbmMask.into());
                }
                if !icon.hbmColor.is_invalid() {
                    let _ = DeleteObject(icon.hbmColor.into());
                }
            }
            dims
        }
    };

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let mut ptr0: *mut c_void = std::ptr::null_mut();
        let mut ptr1: *mut c_void = std::ptr::null_mut();
        let dib0 = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut ptr0, None, 0);
        let dib1 = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut ptr1, None, 0);
        let (dib0, dib1) = match (dib0, dib1) {
            (Ok(d0), Ok(d1)) => (d0, d1),
            (d0, d1) => {
                if let Ok(d) = d0 {
                    let _ = DeleteObject(d.into());
                }
                if let Ok(d) = d1 {
                    let _ = DeleteObject(d.into());
                }
                let _ = DeleteDC(dc);
                return None;
            }
        };
        if ptr0.is_null() || ptr1.is_null() {
            let _ = DeleteObject(dib0.into());
            let _ = DeleteObject(dib1.into());
            let _ = DeleteDC(dc);
            return None;
        }

        let pixels = (w * h) as usize;
        let bytes_len = pixels * 4;
        std::ptr::write_bytes(ptr0.cast::<u8>(), 0x00, bytes_len);
        std::ptr::write_bytes(ptr1.cast::<u8>(), 0xFF, bytes_len);

        let old = SelectObject(dc, HGDIOBJ(dib0.0));
        let _ = DrawIconEx(dc, 0, 0, hicon, w as i32, h as i32, 0, None, DI_NORMAL);
        SelectObject(dc, HGDIOBJ(dib1.0));
        let _ = DrawIconEx(dc, 0, 0, hicon, w as i32, h as i32, 0, None, DI_NORMAL);
        SelectObject(dc, old);
        let _ = GdiFlush();

        let s0 = std::slice::from_raw_parts(ptr0.cast::<u8>(), bytes_len);
        let s1 = std::slice::from_raw_parts(ptr1.cast::<u8>(), bytes_len);
        let out = recover_premultiplied_bgra(s0, s1);

        let _ = DeleteObject(dib0.into());
        let _ = DeleteObject(dib1.into());
        let _ = DeleteDC(dc);
        Some((w, h, out))
    }
}

/// Computes premultiplied BGRA from black-background (`s0`) and white-background (`s1`) buffers.
fn recover_premultiplied_bgra(s0: &[u8], s1: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; s0.len()];
    for ((dst, c0), c1) in out.chunks_exact_mut(4).zip(s0.chunks_exact(4)).zip(s1.chunks_exact(4)) {
        let (b0, g0, r0) = (c0[0], c0[1], c0[2]);
        let (b1, g1, r1) = (c1[0], c1[1], c1[2]);
        if r1 < r0 || g1 < g0 || b1 < b0 {
            // XOR pixel (such as a text I-beam) needs a visible opaque color without underflow.
            dst.copy_from_slice(&[0x20, 0x20, 0x20, 0xFF]);
        } else {
            let da = ((r1 - r0) as u16 + (g1 - g0) as u16 + (b1 - b0) as u16) / 3;
            let a = (255 - da) as u8;
            dst.copy_from_slice(&[b0.min(a), g0.min(a), r0.min(a), a]);
        }
    }
    out
}

/// Maps source-frame `(x, y)` and cursor size scale through a `Placement` rect.
pub fn map_cursor_placement(x: i32, y: i32, origin: Option<(u32, u32)>, dest: Option<RECT>, src_size: (u32, u32)) -> (f32, f32, (f32, f32)) {
    if let Some(rect) = dest {
        let sx = (rect.right - rect.left) as f32 / src_size.0.max(1) as f32;
        let sy = (rect.bottom - rect.top) as f32 / src_size.1.max(1) as f32;
        (rect.left as f32 + x as f32 * sx, rect.top as f32 + y as f32 * sy, (sx, sy))
    } else if let Some((ox, oy)) = origin {
        ((x - ox as i32) as f32, (y - oy as i32) as f32, (1.0, 1.0))
    } else {
        (x as f32, y as f32, (1.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_pixels_do_not_underflow_and_stay_visible() {
        let black = [255, 255, 255, 0, 0, 0, 0, 0];
        let white = [0, 0, 0, 0, 255, 255, 255, 0];
        let out = recover_premultiplied_bgra(&black, &white);
        assert_eq!(&out[0..4], &[0x20, 0x20, 0x20, 0xFF]);
        assert_eq!(&out[4..8], &[0, 0, 0, 0]);
    }

    #[test]
    fn alpha_recovery_clamps_premultiplied_rgb() {
        // Semi-transparent white pixel (50% alpha gives c0 ~ 128, c1 ~ 255, da = 127, a = 128).
        let black = [128, 128, 128, 0];
        let white = [255, 255, 255, 0];
        let out = recover_premultiplied_bgra(&black, &white);
        assert_eq!(out, [128, 128, 128, 128]);
    }

    #[test]
    fn compiled_cursor_shaders_create_overlay_on_d3d11_device() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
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
            CursorOverlay::new(&device).expect("compiled cursor shaders must load on D3D11");
        }
    }
}
