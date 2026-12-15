//! Visual tokens, Windows 11 Mica/dark chrome helpers, and Direct2D vector icons.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext, ID2D1SolidColorBrush, ID2D1StrokeStyle};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW,
    DWMSBT_NONE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::UI::Controls::MARGINS;
use windows_numerics::Vector2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavTab {
    General,
    Source,
    Video,
    Audio,
    GameCapture,
    Hotkeys,
}

impl NavTab {
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Source,
        Self::Video,
        Self::Audio,
        Self::GameCapture,
        Self::Hotkeys,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Source => "Source",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::GameCapture => "Game Capture",
            Self::Hotkeys => "Hotkeys",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub window_bg: D2D1_COLOR_F,
    pub sidebar_bg: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub card_hover: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub control_bg: D2D1_COLOR_F,
    pub control_hover: D2D1_COLOR_F,
    pub control_active: D2D1_COLOR_F,
    pub control_border: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_hover: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    pub accent_fg: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
    pub danger_soft: D2D1_COLOR_F,
    pub warning_bg: D2D1_COLOR_F,
    pub warning_fg: D2D1_COLOR_F,
    pub popup_bg: D2D1_COLOR_F,
    pub track_off: D2D1_COLOR_F,
    pub thumb: D2D1_COLOR_F,
}

impl Palette {
    pub fn new(dark: bool, mica: bool) -> Self {
        if dark {
            Self {
                window_bg: if mica { rgba(0, 0, 0, 0.0) } else { rgb(0x13, 0x16, 0x1D) },
                sidebar_bg: if mica { rgba(0x10, 0x13, 0x1A, 0.48) } else { rgb(0x10, 0x13, 0x1A) },
                card_bg: if mica { rgba(0x1D, 0x22, 0x2D, 0.82) } else { rgb(0x1B, 0x1F, 0x29) },
                card_hover: if mica { rgba(0x23, 0x29, 0x36, 0.88) } else { rgb(0x21, 0x26, 0x33) },
                card_border: rgba(0xFF, 0xFF, 0xFF, 0.08),
                control_bg: rgb(0x24, 0x29, 0x36),
                control_hover: rgb(0x2C, 0x33, 0x43),
                control_active: rgb(0x1E, 0x22, 0x2D),
                control_border: rgba(0xFF, 0xFF, 0xFF, 0.12),
                divider: rgba(0xFF, 0xFF, 0xFF, 0.07),
                text_primary: rgb(0xF2, 0xF4, 0xF8),
                text_secondary: rgb(0xA4, 0xAD, 0xBD),
                text_muted: rgb(0x7E, 0x87, 0x98),
                accent: rgb(0x1F, 0xC7, 0xA9),
                accent_hover: rgb(0x2B, 0xD8, 0xB9),
                accent_soft: rgba(0x1F, 0xC7, 0xA9, 0.15),
                accent_fg: rgb(0x09, 0x14, 0x12),
                danger: rgb(0xEE, 0x47, 0x5E),
                danger_soft: rgba(0xEE, 0x47, 0x5E, 0.15),
                warning_bg: rgba(0xF0, 0xA8, 0x42, 0.14),
                warning_fg: rgb(0xF6, 0xBD, 0x60),
                popup_bg: rgb(0x1F, 0x24, 0x30),
                track_off: rgba(0xFF, 0xFF, 0xFF, 0.16),
                thumb: rgb(0xF4, 0xF6, 0xFA),
            }
        } else {
            Self {
                window_bg: if mica { rgba(0, 0, 0, 0.0) } else { rgb(0xF4, 0xF6, 0xF9) },
                sidebar_bg: if mica { rgba(0xEC, 0xEF, 0xF5, 0.56) } else { rgb(0xEB, 0xEE, 0xF4) },
                card_bg: if mica { rgba(0xFF, 0xFF, 0xFF, 0.88) } else { rgb(0xFF, 0xFF, 0xFF) },
                card_hover: rgb(0xF9, 0xFA, 0xFC),
                card_border: rgba(0x0F, 0x17, 0x2A, 0.08),
                control_bg: rgb(0xF1, 0xF3, 0xF7),
                control_hover: rgb(0xE6, 0xEA, 0xF0),
                control_active: rgb(0xDC, 0xE1, 0xEA),
                control_border: rgba(0x0F, 0x17, 0x2A, 0.12),
                divider: rgba(0x0F, 0x17, 0x2A, 0.07),
                text_primary: rgb(0x14, 0x18, 0x21),
                text_secondary: rgb(0x4E, 0x58, 0x6B),
                text_muted: rgb(0x64, 0x6E, 0x82),
                accent: rgb(0x0D, 0x9F, 0x86),
                accent_hover: rgb(0x0A, 0x8B, 0x75),
                accent_soft: rgba(0x0D, 0x9F, 0x86, 0.12),
                accent_fg: rgb(0xFF, 0xFF, 0xFF),
                danger: rgb(0xD1, 0x2C, 0x43),
                danger_soft: rgba(0xD1, 0x2C, 0x43, 0.12),
                warning_bg: rgba(0xC4, 0x7F, 0x17, 0.12),
                warning_fg: rgb(0x9A, 0x5D, 0x05),
                popup_bg: rgb(0xFF, 0xFF, 0xFF),
                track_off: rgba(0x0F, 0x17, 0x2A, 0.18),
                thumb: rgb(0xFF, 0xFF, 0xFF),
            }
        }
    }
}

pub const fn rgb(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, 1.0)
}

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

pub fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..c }
}

/// Applies dark/light title bar, rounded corners, and Windows 11 Mica when supported.
pub fn apply_window_chrome(hwnd: HWND, dark: bool) -> bool {
    let dark_val = windows::core::BOOL::from(dark);
    let round = DWMWCP_ROUND;
    // COLORREF uses 0x00BBGGRR byte order
    let caption_color: u32 = if dark { 0x001A_1310 } else { 0x00F4_EEEC };
    let text_color: u32 = if dark { 0x00F8_F4F2 } else { 0x0021_1814 };
    let border_color: u32 = if dark { 0x003A_3028 } else { 0x00E0_D8D0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark_val).cast(),
            size_of_val(&dark_val) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const round).cast(),
            size_of_val(&round) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&raw const caption_color).cast(),
            size_of_val(&caption_color) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            (&raw const text_color).cast(),
            size_of_val(&text_color) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_color).cast(),
            size_of_val(&border_color) as u32,
        );
    }

    let wants_mica = crate::platform::sys::transparency_enabled();
    let backdrop = if wants_mica { DWMSBT_MAINWINDOW } else { DWMSBT_NONE };
    let mica_ok = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const backdrop).cast(),
            size_of_val(&backdrop) as u32,
        )
    }
    .is_ok();

    if wants_mica && mica_ok {
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }.is_ok()
    } else {
        let margins = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 0, cyBottomHeight: 0 };
        let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
        false
    }
}

#[derive(Clone, Copy)]
pub enum IconKind {
    Tab(NavTab),
    Search,
    ChevronDown,
    Close,
    Check,
    Crosshair,
    Folder,
}

/// Draws a crisp 1.4px stroke vector icon inside `rect`.
pub fn draw_icon(
    ctx: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    stroke: &ID2D1StrokeStyle,
    kind: IconKind,
    rect: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let pt = |nx: f32, ny: f32| Vector2 { X: rect.left + w * nx, Y: rect.top + h * ny };
    let line = |x0: f32, y0: f32, x1: f32, y1: f32, sw: f32| unsafe {
        ctx.DrawLine(pt(x0, y0), pt(x1, y1), brush, sw, stroke);
    };

    unsafe { brush.SetColor(&color) };
    let sw = (w.min(h) * 0.095).max(1.25);

    match kind {
        IconKind::Tab(NavTab::General) => {
            for (y, dot_x) in [(0.26, 0.36), (0.50, 0.66), (0.74, 0.44)] {
                line(0.14, y, dot_x - 0.10, y, sw);
                line(dot_x + 0.10, y, 0.86, y, sw);
                let e = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                    point: pt(dot_x, y),
                    radiusX: w * 0.09,
                    radiusY: h * 0.09,
                };
                unsafe { ctx.DrawEllipse(&e, brush, sw, stroke) };
            }
        }
        IconKind::Tab(NavTab::Source) => {
            let r = D2D_RECT_F {
                left: rect.left + w * 0.14,
                top: rect.top + h * 0.18,
                right: rect.left + w * 0.86,
                bottom: rect.top + h * 0.70,
            };
            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: r, radiusX: 2.0, radiusY: 2.0 };
            unsafe { ctx.DrawRoundedRectangle(&rr, brush, sw, stroke) };
            line(0.50, 0.70, 0.50, 0.84, sw);
            line(0.32, 0.84, 0.68, 0.84, sw);
        }
        IconKind::Tab(NavTab::Video) => {
            let r = D2D_RECT_F {
                left: rect.left + w * 0.14,
                top: rect.top + h * 0.24,
                right: rect.left + w * 0.66,
                bottom: rect.top + h * 0.76,
            };
            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: r, radiusX: 2.2, radiusY: 2.2 };
            unsafe { ctx.DrawRoundedRectangle(&rr, brush, sw, stroke) };
            line(0.66, 0.42, 0.86, 0.30, sw);
            line(0.86, 0.30, 0.86, 0.70, sw);
            line(0.86, 0.70, 0.66, 0.58, sw);
        }
        IconKind::Tab(NavTab::Audio) => {
            line(0.18, 0.42, 0.32, 0.42, sw);
            line(0.32, 0.42, 0.52, 0.24, sw);
            line(0.52, 0.24, 0.52, 0.76, sw);
            line(0.52, 0.76, 0.32, 0.58, sw);
            line(0.32, 0.58, 0.18, 0.58, sw);
            line(0.18, 0.58, 0.18, 0.42, sw);
            line(0.68, 0.36, 0.74, 0.50, sw);
            line(0.74, 0.50, 0.68, 0.64, sw);
            line(0.81, 0.26, 0.88, 0.50, sw);
            line(0.88, 0.50, 0.81, 0.74, sw);
        }
        IconKind::Tab(NavTab::GameCapture) => {
            let r = D2D_RECT_F {
                left: rect.left + w * 0.12,
                top: rect.top + h * 0.28,
                right: rect.left + w * 0.88,
                bottom: rect.top + h * 0.74,
            };
            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0, radiusY: 4.0 };
            unsafe { ctx.DrawRoundedRectangle(&rr, brush, sw, stroke) };
            line(0.28, 0.51, 0.42, 0.51, sw);
            line(0.35, 0.44, 0.35, 0.58, sw);
            let e1 = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE { point: pt(0.68, 0.45), radiusX: w * 0.045, radiusY: h * 0.045 };
            let e2 = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE { point: pt(0.75, 0.56), radiusX: w * 0.045, radiusY: h * 0.045 };
            unsafe {
                ctx.FillEllipse(&e1, brush);
                ctx.FillEllipse(&e2, brush);
            }
        }
        IconKind::Tab(NavTab::Hotkeys) => {
            let r = D2D_RECT_F {
                left: rect.left + w * 0.12,
                top: rect.top + h * 0.24,
                right: rect.left + w * 0.88,
                bottom: rect.top + h * 0.76,
            };
            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: r, radiusX: 2.2, radiusY: 2.2 };
            unsafe { ctx.DrawRoundedRectangle(&rr, brush, sw, stroke) };
            for x in [0.27, 0.42, 0.58, 0.73] {
                line(x, 0.41, x + 0.01, 0.41, sw);
            }
            line(0.30, 0.60, 0.70, 0.60, sw);
        }
        IconKind::Search => {
            let e = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: pt(0.43, 0.43),
                radiusX: w * 0.25,
                radiusY: h * 0.25,
            };
            unsafe { ctx.DrawEllipse(&e, brush, sw, stroke) };
            line(0.62, 0.62, 0.84, 0.84, sw);
        }
        IconKind::ChevronDown => {
            line(0.24, 0.38, 0.50, 0.64, sw);
            line(0.50, 0.64, 0.76, 0.38, sw);
        }
        IconKind::Close => {
            line(0.26, 0.26, 0.74, 0.74, sw);
            line(0.74, 0.26, 0.26, 0.74, sw);
        }
        IconKind::Check => {
            line(0.20, 0.53, 0.41, 0.74, sw);
            line(0.41, 0.74, 0.80, 0.30, sw);
        }
        IconKind::Crosshair => {
            let e = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: pt(0.50, 0.50),
                radiusX: w * 0.28,
                radiusY: h * 0.28,
            };
            unsafe { ctx.DrawEllipse(&e, brush, sw, stroke) };
            line(0.50, 0.12, 0.50, 0.30, sw);
            line(0.50, 0.70, 0.50, 0.88, sw);
            line(0.12, 0.50, 0.30, 0.50, sw);
            line(0.70, 0.50, 0.88, 0.50, sw);
        }
        IconKind::Folder => {
            line(0.14, 0.26, 0.42, 0.26, sw);
            line(0.42, 0.26, 0.50, 0.34, sw);
            line(0.50, 0.34, 0.86, 0.34, sw);
            line(0.86, 0.34, 0.86, 0.76, sw);
            line(0.86, 0.76, 0.14, 0.76, sw);
            line(0.14, 0.76, 0.14, 0.26, sw);
        }
    }
}
