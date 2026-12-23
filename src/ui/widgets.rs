//! Lightweight retained-state widgets and hit-test primitives for Direct2D.

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS;

use super::renderer::{Renderer, TextKind};
use super::theme::{IconKind, Palette, draw_icon, with_alpha};
use crate::config::{AudioTracks, GameCaptureMode, OpenGlCaptureMode, Resolution, Sound, VideoCodec};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CursorKind {
    Arrow,
    Hand,
    IBeam,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TextKey {
    Upload(super::sharing::Field),
    Search,
    ReplaySeconds,
    Fps,
    Bitrate,
    RegionX,
    RegionY,
    RegionW,
    RegionH,
    WindowFilter,
    WindowTitleMatch,
    GameAppAdd,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DropdownId {
    SystemAudioDevice,
    MicDevice,
    AddRunningApp,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum HotkeySlot {
    SaveReplay,
    Record,
    Pause,
    Replay,
}

#[derive(Clone, Debug)]
pub enum UiAction {
    Upload(super::sharing::Action),
    SelectTab(super::theme::NavTab),
    FocusText(TextKey),
    ClearSearch,
    ToggleAutoReplay,
    BrowseOutputDir,
    OpenOutputDir,
    ToggleFlashHud,
    ToggleToast,
    ToggleAutoUpdate,
    CheckForUpdates,
    InstallUpdateNow,
    DismissUpdateBanner,

    SetSourceKindDisplay,
    SetSourceKindWindow,
    SelectMonitor { index: usize, is_primary: bool },
    ToggleFollowPrimary,
    RefreshSources,
    PickWindowOnScreen,
    SelectWindow { title: String },
    SelectRegionVisual,
    ClearRegion,
    ToggleCursor,
    ToggleStretch169,

    SetResolution(Resolution),
    SetFpsPreset(u32),
    SetCodec(VideoCodec),
    SetEncoderBackend(crate::config::EncoderBackend),
    SetEncoderPreset(crate::config::EncoderPreset),
    SetEncoderGpu(crate::config::GpuPreference),
    SetQualityMode(QualityModeChoice),
    SetCqpPreset(u32),
    SetKeyframe(u32),
    ToggleCfr,

    ToggleSystemAudio,
    ToggleMic,
    OpenDropdown(DropdownId, D2D_RECT_F),
    PickDropdownItem(DropdownId, usize),
    SetAudioTracks(AudioTracks),

    SetGameCapture(GameCaptureMode),
    ToggleSmallWindows,
    RemoveGameApp(usize),
    AddGameAppSubmit,
    AutoDetectGames,
    DismissGameScan,
    SetOpenGlMode(OpenGlCaptureMode),
    ToggleGamePriority,

    StartHotkeyCapture(HotkeySlot),
    ClearHotkey(HotkeySlot),
    ResetDefaultHotkeys,
    BrowseSound(Sound),
    PreviewSound(Sound),
    ResetSound(Sound),

    StartSlider(SliderId, D2D_RECT_F),
    ScrollTrackClick(f32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QualityModeChoice {
    Low,
    Medium,
    High,
    Cqp,
    Bitrate,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SliderId {
    ReplaySeconds,
    Cqp,
    SystemVolume,
    MicVolume,
    SoundVolume,
}

#[derive(Clone)]
pub struct HitBox {
    pub id: u64,
    pub rect: D2D_RECT_F,
    pub action: UiAction,
    pub cursor: CursorKind,
    pub enabled: bool,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

pub fn inset(r: D2D_RECT_F, dx: f32, dy: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left + dx, top: r.top + dy, right: r.right - dx, bottom: r.bottom - dy }
}

pub fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

#[derive(Clone, Default)]
pub struct TextBoxState {
    pub text: String,
    pub cursor: usize,
    pub select_all: bool,
}

impl TextBoxState {
    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
        self.select_all = false;
    }

    fn delete_selected(&mut self) -> bool {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
            true
        } else {
            false
        }
    }

    pub fn insert_char(&mut self, ch: char) {
        self.delete_selected();
        let idx = self.cursor.min(self.text.len());
        self.text.insert(idx, ch);
        self.cursor = idx + ch.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        self.delete_selected();
        let idx = self.cursor.min(self.text.len());
        self.text.insert_str(idx, s);
        self.cursor = idx + s.len();
    }

    pub fn backspace(&mut self) {
        if self.delete_selected() || self.cursor == 0 {
            return;
        }
        let prev = prev_char_boundary(&self.text, self.cursor);
        self.text.drain(prev..self.cursor);
        self.cursor = prev;
    }

    pub fn delete(&mut self) {
        if self.delete_selected() || self.cursor >= self.text.len() {
            return;
        }
        let next = next_char_boundary(&self.text, self.cursor);
        self.text.drain(self.cursor..next);
    }

    pub fn move_left(&mut self) {
        self.select_all = false;
        self.cursor = prev_char_boundary(&self.text, self.cursor);
    }

    pub fn move_right(&mut self) {
        self.select_all = false;
        self.cursor = next_char_boundary(&self.text, self.cursor);
    }

    pub fn move_home(&mut self) {
        self.select_all = false;
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.select_all = false;
        self.cursor = self.text.len();
    }

    pub fn click_at(&mut self, r: &Renderer, box_rect: D2D_RECT_F, pad_left: f32, click_x: f32) {
        self.select_all = false;
        let inner_w = (box_rect.right - box_rect.left - pad_left - 8.0).max(10.0);
        let Some(layout) = r.create_layout(&self.text, TextKind::Label, inner_w, 28.0) else {
            self.cursor = self.text.len();
            return;
        };
        let rel_x = (click_x - (box_rect.left + pad_left)).max(0.0);
        let mut trailing = windows::core::BOOL(0);
        let mut inside = windows::core::BOOL(0);
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        if unsafe { layout.HitTestPoint(rel_x, 8.0, &mut trailing, &mut inside, &mut metrics) }.is_ok() {
            let utf16_pos = metrics.textPosition as usize + usize::from(trailing.as_bool());
            self.cursor = utf16_offset_to_utf8(&self.text, utf16_pos);
        } else {
            self.cursor = self.text.len();
        }
    }
}

fn prev_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    if idx == 0 {
        return 0;
    }
    idx -= 1;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    if idx >= s.len() {
        return s.len();
    }
    idx += 1;
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn utf16_offset_to_utf8(s: &str, utf16_pos: usize) -> usize {
    let mut u16_count = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_count >= utf16_pos {
            return byte_idx;
        }
        u16_count += ch.len_utf16();
    }
    s.len()
}

fn utf8_offset_to_utf16(s: &str, byte_pos: usize) -> u32 {
    s[..byte_pos.min(s.len())].encode_utf16().count() as u32
}

pub fn clipboard_read_text() -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(handle.0));
            if ptr.is_null() {
                return None;
            }
            let wide_ptr = ptr as *const u16;
            let mut len = 0usize;
            while *wide_ptr.add(len) != 0 && len < 4096 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(wide_ptr, len));
            let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(handle.0));
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn draw_toggle(
    r: &Renderer,
    p: &Palette,
    bounds: D2D_RECT_F,
    anim_t: f32,
    hovered: bool,
    enabled: bool,
) {
    let h = bounds.bottom - bounds.top;
    let rad = h * 0.5;
    let fill = if anim_t > 0.5 {
        if !enabled {
            with_alpha(p.accent, 0.45)
        } else if hovered {
            p.accent_hover
        } else {
            p.accent
        }
    } else if !enabled {
        with_alpha(p.track_off, 0.5)
    } else if hovered {
        p.control_hover
    } else {
        p.track_off
    };

    r.fill_round(bounds, rad, fill);
    if anim_t <= 0.5 {
        r.stroke_round(bounds, rad, p.control_border, 1.0);
    }

    let knob_r = (h - 6.0) * 0.5;
    let left_cx = bounds.left + 3.0 + knob_r;
    let right_cx = bounds.right - 3.0 - knob_r;
    let cx = left_cx + (right_cx - left_cx) * anim_t;
    let cy = (bounds.top + bounds.bottom) * 0.5;
    let thumb_color = if anim_t > 0.5 { p.accent_fg } else if enabled { p.thumb } else { p.text_muted };
    r.fill_circle(cx, cy, knob_r, thumb_color);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Subtle,
}

pub fn draw_button(
    r: &Renderer,
    p: &Palette,
    bounds: D2D_RECT_F,
    label: &str,
    style: ButtonStyle,
    hovered: bool,
    enabled: bool,
    icon: Option<IconKind>,
) {
    let (bg, border, fg) = match style {
        ButtonStyle::Primary => {
            let bg = if !enabled {
                with_alpha(p.accent, 0.35)
            } else if hovered {
                p.accent_hover
            } else {
                p.accent
            };
            (bg, None, if enabled { p.accent_fg } else { with_alpha(p.accent_fg, 0.6) })
        }
        ButtonStyle::Secondary => {
            let bg = if !enabled {
                with_alpha(p.control_bg, 0.5)
            } else if hovered {
                p.control_hover
            } else {
                p.control_bg
            };
            let fg = if enabled { p.text_primary } else { p.text_muted };
            (bg, Some(p.control_border), fg)
        }
        ButtonStyle::Subtle => {
            let bg = if hovered && enabled { p.control_hover } else { with_alpha(p.control_bg, 0.0) };
            let fg = if enabled { p.text_secondary } else { p.text_muted };
            (bg, None, fg)
        }
    };

    if bg.a > 0.0 {
        r.fill_round(bounds, 6.0, bg);
    }
    if let Some(b) = border {
        r.stroke_round(bounds, 6.0, b, 1.0);
    }

    if let Some(kind) = icon {
        let icon_sz = 14.0;
        let text_w = r.measure_text(label, TextKind::Center, 200.0).0;
        let total_w = icon_sz + 6.0 + text_w;
        let start_x = ((bounds.left + bounds.right) - total_w) * 0.5;
        let cy = (bounds.top + bounds.bottom) * 0.5;
        draw_icon(
            &r.ctx,
            &r.brush,
            &r.stroke,
            kind,
            rect(start_x, cy - icon_sz * 0.5, icon_sz, icon_sz),
            fg,
        );
        r.draw_text(
            label,
            TextKind::Small,
            rect(start_x + icon_sz + 6.0, bounds.top, text_w + 8.0, bounds.bottom - bounds.top),
            fg,
            true,
        );
    } else {
        let kind = if style == ButtonStyle::Primary { TextKind::CenterBold } else { TextKind::Center };
        r.draw_text(label, kind, bounds, fg, true);
    }
}

pub fn draw_text_box(
    r: &Renderer,
    p: &Palette,
    bounds: D2D_RECT_F,
    state: &TextBoxState,
    placeholder: &str,
    focused: bool,
    hovered: bool,
    enabled: bool,
    caret_visible: bool,
    leading_icon: Option<IconKind>,
) {
    let bg = if !enabled {
        with_alpha(p.control_bg, 0.45)
    } else if focused {
        p.control_active
    } else if hovered {
        p.control_hover
    } else {
        p.control_bg
    };
    let border = if focused { p.focus } else { p.control_border };
    r.fill_round(bounds, 6.0, bg);
    r.stroke_round(bounds, 6.0, border, if focused { 1.4 } else { 1.0 });

    let pad_left = if let Some(kind) = leading_icon {
        let cy = (bounds.top + bounds.bottom) * 0.5;
        draw_icon(&r.ctx, &r.brush, &r.stroke, kind, rect(bounds.left + 9.0, cy - 7.0, 14.0, 14.0), p.text_muted);
        28.0
    } else {
        10.0
    };

    let text_rect = rect(
        bounds.left + pad_left,
        bounds.top + 5.0,
        (bounds.right - bounds.left - pad_left - 8.0).max(8.0),
        (bounds.bottom - bounds.top - 10.0).max(16.0),
    );
    r.push_clip(inset(bounds, 2.0, 2.0));

    if state.text.is_empty() {
        r.draw_text(placeholder, TextKind::Desc, rect(text_rect.left, bounds.top + 6.0, text_rect.right - text_rect.left, 20.0), p.text_muted, true);
    }

    let layout = r.create_layout(&state.text, TextKind::Label, 4096.0, text_rect.bottom - text_rect.top);
    let mut caret_x = text_rect.left;
    let mut scroll_x = 0.0f32;

    if let Some(ref lay) = layout {
        let mut hx = 0.0f32;
        let mut hy = 0.0f32;
        let mut hm = DWRITE_HIT_TEST_METRICS::default();
        let u16_pos = utf8_offset_to_utf16(&state.text, state.cursor);
        if unsafe { lay.HitTestTextPosition(u16_pos, false, &mut hx, &mut hy, &mut hm) }.is_ok() {
            let avail_w = text_rect.right - text_rect.left;
            if hx > avail_w - 4.0 {
                scroll_x = hx - (avail_w - 6.0);
            }
            caret_x = text_rect.left + hx - scroll_x;
        }
        if focused && state.select_all && !state.text.is_empty() {
            let w = r.measure_text(&state.text, TextKind::Label, 4096.0).0;
            r.fill_rect(
                rect(text_rect.left, bounds.top + 5.0, w.min(text_rect.right - text_rect.left), bounds.bottom - bounds.top - 10.0),
                with_alpha(p.focus, 0.22),
            );
        }
        if !state.text.is_empty() {
            let fg = if enabled { p.text_primary } else { p.text_muted };
            r.draw_layout(lay, text_rect.left - scroll_x, bounds.top + 5.0, fg, false);
        }
    }

    if focused && enabled && caret_visible {
        r.draw_line(caret_x, bounds.top + 6.0, caret_x, bounds.bottom - 6.0, p.focus, 1.5);
    }

    r.pop_clip();
}

pub fn draw_slider(
    r: &Renderer,
    p: &Palette,
    track_rect: D2D_RECT_F,
    t: f32,
    hovered: bool,
    dragging: bool,
    enabled: bool,
) {
    let t = t.clamp(0.0, 1.0);
    let cy = (track_rect.top + track_rect.bottom) * 0.5;
    let bar_h = 4.0;
    let bar = D2D_RECT_F {
        left: track_rect.left,
        top: cy - bar_h * 0.5,
        right: track_rect.right,
        bottom: cy + bar_h * 0.5,
    };
    r.fill_round(bar, 2.0, p.track_off);

    let thumb_x = track_rect.left + (track_rect.right - track_rect.left) * t;
    let active_bar = D2D_RECT_F { right: thumb_x.max(track_rect.left + 2.0), ..bar };
    let fill = if enabled { p.accent } else { with_alpha(p.accent, 0.4) };
    r.fill_round(active_bar, 2.0, fill);

    if enabled && (hovered || dragging) {
        r.fill_circle(thumb_x, cy, 11.0, p.accent_soft);
    }
    let radius = if dragging { 7.5 } else { 6.5 };
    r.fill_circle(thumb_x, cy, radius, if enabled { p.accent } else { p.text_muted });
    r.fill_circle(thumb_x, cy, 2.8, if enabled { p.accent_fg } else { p.card_bg });
}

pub fn draw_dropdown_button(
    r: &Renderer,
    p: &Palette,
    bounds: D2D_RECT_F,
    text: &str,
    open: bool,
    hovered: bool,
    enabled: bool,
) {
    let bg = if !enabled {
        with_alpha(p.control_bg, 0.45)
    } else if open {
        p.control_active
    } else if hovered {
        p.control_hover
    } else {
        p.control_bg
    };
    let border = if open { p.focus } else { p.control_border };
    r.fill_round(bounds, 6.0, bg);
    r.stroke_round(bounds, 6.0, border, if open { 1.4 } else { 1.0 });

    let text_rect = rect(bounds.left + 10.0, bounds.top, (bounds.right - bounds.left - 34.0).max(16.0), bounds.bottom - bounds.top);
    let fg = if enabled { p.text_primary } else { p.text_muted };
    r.draw_text(text, TextKind::Small, text_rect, fg, true);

    let cy = (bounds.top + bounds.bottom) * 0.5;
    draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::ChevronDown, rect(bounds.right - 22.0, cy - 6.0, 12.0, 12.0), p.text_secondary);
}

pub fn draw_card_frame(r: &Renderer, p: &Palette, bounds: D2D_RECT_F, selected: bool, hovered: bool) {
    let bg = if selected {
        p.selection
    } else if hovered {
        p.card_hover
    } else {
        p.card_bg
    };
    let border = if selected { p.focus } else { p.card_border };
    r.fill_round(bounds, 8.0, bg);
    r.stroke_round(bounds, 8.0, border, if selected { 1.3 } else { 1.0 });
}

pub fn draw_setting_card_text(
    r: &Renderer,
    p: &Palette,
    card_rect: D2D_RECT_F,
    title: &str,
    desc: &str,
    right_reserved_w: f32,
    enabled: bool,
) -> f32 {
    let text_w = (card_rect.right - card_rect.left - 32.0 - right_reserved_w).max(120.0);
    let title_h = r.measure_text(title, TextKind::Label, text_w).1;
    let desc_h = if desc.is_empty() { 0.0 } else { r.measure_text(desc, TextKind::Desc, text_w).1 };
    let total = if desc.is_empty() {
        title_h + 24.0
    } else {
        title_h + 3.0 + desc_h + 24.0
    }
    .max(54.0);

    let y = card_rect.top + 12.0;
    let title_fg = if enabled { p.text_primary } else { p.text_muted };
    let desc_fg = if enabled { p.text_secondary } else { p.text_muted };
    r.draw_text(title, TextKind::Label, rect(card_rect.left + 16.0, y, text_w, title_h + 4.0), title_fg, false);
    if !desc.is_empty() {
        r.draw_text(
            desc,
            TextKind::Desc,
            rect(card_rect.left + 16.0, y + title_h + 3.0, text_w, desc_h + 4.0),
            desc_fg,
            false,
        );
    }
    total
}

pub fn measure_setting_card_height(r: &Renderer, card_w: f32, title: &str, desc: &str, right_reserved_w: f32) -> f32 {
    let text_w = (card_w - 32.0 - right_reserved_w).max(120.0);
    let title_h = r.measure_text(title, TextKind::Label, text_w).1;
    let desc_h = if desc.is_empty() { 0.0 } else { r.measure_text(desc, TextKind::Desc, text_w).1 };
    if desc.is_empty() {
        title_h + 24.0
    } else {
        title_h + 3.0 + desc_h + 24.0
    }
    .max(54.0)
}
