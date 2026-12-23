//! Direct3D 11, Direct2D DeviceContext, DirectWrite, and DirectComposition renderer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINE_JOIN_ROUND,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES1, D2D1CreateFactory, ID2D1Bitmap1,
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain2,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::core::{Interface, Owned, w};
use windows_numerics::Vector2;

use super::theme::rgb;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKind {
    Title,
    Nav,
    NavSelected,
    Label,
    Desc,
    Small,
    SmallRight,
    Mono,
    Center,
    CenterBold,
}

pub struct TextFormats {
    pub title: IDWriteTextFormat,
    pub nav: IDWriteTextFormat,
    pub nav_selected: IDWriteTextFormat,
    pub label: IDWriteTextFormat,
    pub desc: IDWriteTextFormat,
    pub small: IDWriteTextFormat,
    pub small_right: IDWriteTextFormat,
    pub mono: IDWriteTextFormat,
    pub center: IDWriteTextFormat,
    pub center_bold: IDWriteTextFormat,
}

impl TextFormats {
    pub fn get(&self, kind: TextKind) -> &IDWriteTextFormat {
        match kind {
            TextKind::Title => &self.title,
            TextKind::Nav => &self.nav,
            TextKind::NavSelected => &self.nav_selected,
            TextKind::Label => &self.label,
            TextKind::Desc => &self.desc,
            TextKind::Small => &self.small,
            TextKind::SmallRight => &self.small_right,
            TextKind::Mono => &self.mono,
            TextKind::Center => &self.center,
            TextKind::CenterBold => &self.center_bold,
        }
    }
}

// Key by format and DIP bounds so moving a row reuses the shaped glyphs.
#[derive(Default)]
struct LayoutCache {
    entries: HashMap<(TextKind, u32, u32), HashMap<String, IDWriteTextLayout>>,
    count: usize,
}

pub struct Renderer {
    _d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub ctx: ID2D1DeviceContext,
    _dcomp: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    pub frame_ready: Owned<HANDLE>,
    swap_chain: IDXGISwapChain2,
    target: Option<ID2D1Bitmap1>,
    pub brush: ID2D1SolidColorBrush,
    pub stroke: ID2D1StrokeStyle,
    dwrite: IDWriteFactory,
    formats: TextFormats,
    layouts: RefCell<LayoutCache>,
    icons: HashMap<isize, Option<ID2D1Bitmap1>>,
    thumbs: HashMap<PathBuf, Option<ID2D1Bitmap1>>,
    pub size_px: (u32, u32),
    pub dpi: f32,
}

impl Renderer {
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<Self> {
        let d3d_device = create_d3d_device()?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let d2d_factory: ID2D1Factory1 = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device)? };
        let ctx = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };

        let adapter = unsafe { dxgi_device.GetAdapter()? };
        let factory2: IDXGIFactory2 = unsafe { adapter.GetParent()? };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width_px.max(1),
            Height: height_px.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        };
        let swap_chain: IDXGISwapChain2 = unsafe {
            factory2.CreateSwapChainForComposition(&d3d_device, &desc, None)?.cast()?
        };
        unsafe { swap_chain.SetMaximumFrameLatency(1)? };
        let frame_ready = unsafe { Owned::new(swap_chain.GetFrameLatencyWaitableObject()) };
        if frame_ready.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }

        let dcomp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device)? };
        let dcomp_target = unsafe { dcomp.CreateTargetForHwnd(hwnd, true)? };
        let dcomp_visual = unsafe { dcomp.CreateVisual()? };
        unsafe {
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            dcomp.Commit()?;
        }

        let brush = unsafe { ctx.CreateSolidColorBrush(&rgb(255, 255, 255), None)? };
        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
            ..Default::default()
        };
        let stroke: ID2D1StrokeStyle = unsafe { d2d_factory.CreateStrokeStyle(&stroke_props, None)? }.into();

        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let formats = create_text_formats(&dwrite)?;

        let mut renderer = Self {
            _d3d_device: d3d_device,
            _d2d_factory: d2d_factory,
            _d2d_device: d2d_device,
            ctx,
            _dcomp: dcomp,
            frame_ready,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            swap_chain,
            target: None,
            brush,
            stroke,
            dwrite,
            formats,
            layouts: RefCell::default(),
            icons: HashMap::new(),
            thumbs: HashMap::new(),
            size_px: (width_px.max(1), height_px.max(1)),
            dpi: dpi.max(96.0),
        };
        renderer.bind_backbuffer()?;
        renderer.update_text_rendering(hwnd);
        Ok(renderer)
    }

    pub fn update_text_rendering(&self, hwnd: HWND) {
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if let Ok(params) = self.dwrite.CreateMonitorRenderingParams(monitor) {
                self.ctx.SetTextRenderingParams(&params);
            }
            self.ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }
    }

    fn bind_backbuffer(&mut self) -> windows::core::Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swap_chain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bmp = self.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.ctx.SetDpi(self.dpi, self.dpi);
            self.ctx.SetTarget(&bmp);
            self.target = Some(bmp);
        }
        Ok(())
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        self.dpi = dpi.max(96.0);
        if (w, h) != self.size_px {
            *self.layouts.get_mut() = LayoutCache::default();
            unsafe { self.ctx.SetTarget(None) };
            self.target = None;
            unsafe {
                self.swap_chain
                    .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT)?;
            }
            self.size_px = (w, h);
            self.bind_backbuffer()?;
        } else {
            unsafe { self.ctx.SetDpi(self.dpi, self.dpi) };
        }
        Ok(())
    }

    pub fn dip_size(&self) -> (f32, f32) {
        let scale = 96.0 / self.dpi;
        (self.size_px.0 as f32 * scale, self.size_px.1 as f32 * scale)
    }

    pub fn begin(&self, clear_color: D2D1_COLOR_F) {
        unsafe {
            self.ctx.BeginDraw();
            self.ctx.Clear(Some(&clear_color));
        }
    }

    pub fn end(&self) -> windows::core::Result<()> {
        unsafe {
            self.ctx.EndDraw(None, None)?;
            self.swap_chain.Present(1, Default::default()).ok()?;
        }
        Ok(())
    }

    pub fn fill_rect(&self, rect: D2D_RECT_F, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.FillRectangle(&rect, &self.brush);
        }
    }

    pub fn fill_round(&self, rect: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius };
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    pub fn stroke_round(&self, rect: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius };
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawRoundedRectangle(&rr, &self.brush, width, None);
        }
    }

    pub fn fill_circle(&self, x: f32, y: f32, r: f32, color: D2D1_COLOR_F) {
        let e = D2D1_ELLIPSE { point: Vector2 { X: x, Y: y }, radiusX: r, radiusY: r };
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.FillEllipse(&e, &self.brush);
        }
    }

    pub fn draw_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, color: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawLine(
                Vector2 { X: x0, Y: y0 },
                Vector2 { X: x1, Y: y1 },
                &self.brush,
                width,
                Some(&self.stroke),
            );
        }
    }

    pub fn push_clip(&self, rect: D2D_RECT_F) {
        unsafe {
            self.ctx.PushAxisAlignedClip(&rect, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn pop_clip(&self) {
        unsafe { self.ctx.PopAxisAlignedClip() };
    }

    pub fn snap(&self, dip: f32) -> f32 {
        let scale = self.dpi / 96.0;
        (dip * scale).round() / scale
    }

    pub fn draw_text(&self, text: &str, kind: TextKind, rect: D2D_RECT_F, color: D2D1_COLOR_F, clip: bool) {
        if text.is_empty() || rect.bottom <= 0.0 || rect.top >= self.dip_size().1 {
            return;
        }
        let height = if !clip && matches!(kind, TextKind::Label | TextKind::Desc) {
            // Top-aligned labels can share the layout used to measure the card.
            4096.0
        } else {
            rect.bottom - rect.top
        };
        if let Some(layout) = self.create_layout(text, kind, rect.right - rect.left, height) {
            self.draw_layout(&layout, rect.left, rect.top, color, clip);
        }
    }

    pub fn measure_text(&self, text: &str, kind: TextKind, max_w: f32) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, 16.0);
        }
        let Some(layout) = self.create_layout(text, kind, max_w.max(1.0), 4096.0) else {
            return (max_w.min(120.0), 18.0);
        };
        let mut metrics = Default::default();
        if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
            (metrics.widthIncludingTrailingWhitespace, metrics.height)
        } else {
            (max_w.min(120.0), 18.0)
        }
    }

    pub fn create_layout(&self, text: &str, kind: TextKind, max_w: f32, max_h: f32) -> Option<IDWriteTextLayout> {
        let (w, h) = (max_w.max(1.0), max_h.max(1.0));
        let key = (kind, w.to_bits(), h.to_bits());
        let mut cache = self.layouts.borrow_mut();
        if let Some(layout) = cache.entries.get(&key).and_then(|entries| entries.get(text)) {
            return Some(layout.clone());
        }

        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe { self.dwrite.CreateTextLayout(&wide, self.formats.get(kind), w, h) }.ok()?;
        if text.len() <= 1024 {
            // Bound retained window titles, search terms and changing values.
            if cache.count >= 384 {
                *cache = LayoutCache::default();
            }
            cache.entries.entry(key).or_default().insert(text.to_owned(), layout.clone());
            cache.count += 1;
        }
        Some(layout)
    }

    pub fn draw_layout(&self, layout: &IDWriteTextLayout, x: f32, y: f32, color: D2D1_COLOR_F, clip: bool) {
        let mut options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
        if clip {
            options |= D2D1_DRAW_TEXT_OPTIONS_CLIP;
        }
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawTextLayout(
                Vector2 { X: self.snap(x), Y: self.snap(y) },
                layout,
                &self.brush,
                options,
            );
        }
    }

    pub fn cache_icon(&mut self, key: isize, bgra: Option<&(u32, u32, Vec<u8>)>) -> Option<&ID2D1Bitmap1> {
        if !self.icons.contains_key(&key) {
            let bmp = bgra.and_then(|(w, h, bytes)| {
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    ..Default::default()
                };
                unsafe {
                    self.ctx
                        .CreateBitmap(D2D_SIZE_U { width: *w, height: *h }, Some(bytes.as_ptr().cast()), w * 4, &props)
                }
                .ok()
            });
            self.icons.insert(key, bmp);
        }
        self.icons.get(&key).and_then(|o| o.as_ref())
    }

    pub fn clear_icons(&mut self) {
        self.icons.clear();
    }

    pub fn has_thumb(&self, path: &Path) -> bool {
        self.thumbs.contains_key(path)
    }

    pub fn get_thumb(&self, path: &Path) -> Option<&ID2D1Bitmap1> {
        self.thumbs.get(path).and_then(|o| o.as_ref())
    }

    pub fn insert_thumb(&mut self, path: PathBuf, bgra: Option<(u32, u32, Vec<u8>)>) {
        if self.thumbs.len() >= 64 {
            self.thumbs.clear();
        }
        let bmp = bgra.and_then(|(w, h, bytes)| {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            unsafe {
                self.ctx
                    .CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(bytes.as_ptr().cast()), w * 4, &props)
            }
            .ok()
        });
        self.thumbs.insert(path, bmp);
    }

    pub fn draw_bitmap(&self, bmp: &ID2D1Bitmap1, rect: D2D_RECT_F) {
        unsafe {
            self.ctx.DrawBitmap(
                bmp,
                Some(&rect),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        }
    }
}

fn create_d3d_device() -> windows::core::Result<ID3D11Device> {
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if res.is_ok()
            && let Some(dev) = device
        {
            return Ok(dev);
        }
    }
    Err(windows::core::Error::from_thread())
}

fn create_text_formats(dwrite: &IDWriteFactory) -> windows::core::Result<TextFormats> {
    let has_var = unsafe {
        let mut coll = None;
        dwrite.GetSystemFontCollection(&mut coll, false).is_ok()
            && coll.is_some_and(|c| {
                let mut idx = 0;
                let mut exists = windows::Win32::Foundation::FALSE;
                c.FindFamilyName(w!("Segoe UI Variable Text"), &mut idx, &mut exists).is_ok() && exists.as_bool()
            })
    };
    let family = if has_var { w!("Segoe UI Variable Text") } else { w!("Segoe UI") };
    let display = if has_var { w!("Segoe UI Variable Display") } else { w!("Segoe UI") };

    let make = |font: windows::core::PCWSTR,
                weight: DWRITE_FONT_WEIGHT,
                size: f32,
                align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
                valign: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
                wrap: windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING|
     -> windows::core::Result<IDWriteTextFormat> {
        let fmt = unsafe {
            dwrite.CreateTextFormat(
                font,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-US"),
            )?
        };
        unsafe {
            fmt.SetTextAlignment(align)?;
            fmt.SetParagraphAlignment(valign)?;
            fmt.SetWordWrapping(wrap)?;
        }
        Ok(fmt)
    };

    Ok(TextFormats {
        title: make(display, DWRITE_FONT_WEIGHT_SEMI_BOLD, 21.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        nav: make(family, DWRITE_FONT_WEIGHT_MEDIUM, 13.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        nav_selected: make(family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        label: make(family, DWRITE_FONT_WEIGHT_MEDIUM, 13.5, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP)?,
        desc: make(family, DWRITE_FONT_WEIGHT_NORMAL, 11.5, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP)?,
        small: make(family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        small_right: make(family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        mono: make(family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        center: make(family, DWRITE_FONT_WEIGHT_MEDIUM, 12.5, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
        center_bold: make(family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
    })
}
