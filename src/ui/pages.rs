//! Settings layout, settings categories, search view, and adaptive setting cards.

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use super::renderer::{Renderer, TextKind};
use super::source_ui::{draw_monitor_diagram, draw_window_picker};
use super::theme::{IconKind, NavTab, Palette, draw_icon, with_alpha};
use super::widgets::{
    ButtonStyle, CursorKind, DropdownId, HitBox, HotkeySlot, QualityModeChoice, SliderId,
    TextBoxState, TextKey, UiAction, draw_button, draw_card_frame, draw_dropdown_button,
    draw_setting_card_text, draw_slider, draw_text_box, draw_toggle, inset,
    measure_setting_card_height, rect,
};
use crate::config::{
    AudioTracks, Config, EncoderBackend, EncoderPreset, GameCaptureMode, GpuPreference,
    OpenGlCaptureMode, Quality, Resolution, Sound, SourceTarget, VideoCodec,
};
use crate::platform::audio::{self, AudioDeviceInfo};
use crate::platform::capture::{MonitorInfo, WindowInfo};
use crate::platform::encoder::EncoderProbeReport;
use crate::platform::hook::DetectedGamesReport;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceTabMode {
    Display,
    Window,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingItem {
    Uploads,
    OutputFolder,
    AutoReplay,
    ReplaySeconds,
    FlashHud,
    ToastNotifications,
    AppUpdates,
    AutoUpdate,
    SourcePicker,
    RegionPicker,
    Cursor,
    Stretch169,
    Resolution,
    Fps,
    Codec,
    EncoderBackend,
    EncoderPreset,
    EncoderGpu,
    Quality,
    KeyframeInterval,
    Cfr,
    SystemAudio,
    Microphone,
    AudioTracks,
    GameCaptureMode,
    GameCaptureSmallWindows,
    GameCaptureApps,
    OpenGlMode,
    GamePriority,
    Hotkeys,
    HotkeySounds,
}

impl SettingItem {
    pub fn tab(self) -> NavTab {
        match self {
            Self::Uploads => NavTab::Uploads,
            Self::OutputFolder
            | Self::AutoReplay
            | Self::ReplaySeconds
            | Self::FlashHud
            | Self::ToastNotifications
            | Self::AppUpdates
            | Self::AutoUpdate => NavTab::General,
            Self::SourcePicker | Self::RegionPicker | Self::Cursor | Self::Stretch169 => NavTab::Source,
            Self::Resolution
            | Self::Fps
            | Self::Codec
            | Self::EncoderBackend
            | Self::EncoderPreset
            | Self::EncoderGpu
            | Self::Quality
            | Self::KeyframeInterval
            | Self::Cfr => NavTab::Video,
            Self::SystemAudio | Self::Microphone | Self::AudioTracks => NavTab::Audio,
            Self::GameCaptureMode
            | Self::GameCaptureSmallWindows
            | Self::GameCaptureApps
            | Self::OpenGlMode
            | Self::GamePriority => NavTab::GameCapture,
            Self::Hotkeys | Self::HotkeySounds => NavTab::Hotkeys,
        }
    }

    fn search_haystack(self) -> &'static str {
        match self {
            Self::Uploads => "auto upload uploads savedly scuttled okfile catbox gofile filebin tmpfiles pixelvault s3 r2 provider share link clipboard history clips services",
            Self::OutputFolder => "save output folder directory path videos output_dir",
            Self::AutoReplay => "auto start instant replay launch startup auto_replay",
            Self::ReplaySeconds => "replay buffer seconds duration length ram memory replay_seconds",
            Self::FlashHud => "status pill hud overlay feedback flash_hud",
            Self::ToastNotifications => "windows toast notifications alerts banner toast_notifications",
            Self::AppUpdates => "app updates check github version release latest update",
            Self::AutoUpdate => "auto update automatic updates github release auto_update",
            Self::SourcePicker => "source display monitor screen window capture target primary_monitor",
            Self::RegionPicker => "region crop area rectangle screen bounds x y width height",
            Self::Cursor => "cursor mouse pointer show hide",
            Self::Stretch169 => "stretch 16:9 widescreen narrow 4:3 portrait aspect stretch_16_9",
            Self::Resolution => "resolution 1080p 1440p 720p native scale height",
            Self::Fps => "fps frame rate frames per second 60 120 144 240",
            Self::Codec => "codec h264 h.264 hevc h265 av1 encoder",
            Self::EncoderBackend => "encoder backend nvidia nvenc amd amf intel quicksync vdenc fixed function fast encode qsv onevpl media foundation mf intel_fast_encode encoder_backend",
            Self::EncoderPreset => "encoder preset speed quality fast balanced encoder_preset",
            Self::EncoderGpu => "gpu adapter display dedicated multi gpu routing encoder_gpu",
            Self::Quality => "quality low medium high cqp bitrate kbps clarity sharpness size",
            Self::KeyframeInterval => "keyframe interval gop seek scrubbing keyframe_interval",
            Self::Cfr => "cfr constant frame rate variable vfr sync editor",
            Self::SystemAudio => "system desktop game audio speakers volume wasapi system_audio system_device system_volume",
            Self::Microphone => "microphone mic input voice volume device mic_volume mic_device",
            Self::AudioTracks => "audio tracks mixed separate mp4 layout audio_tracks",
            Self::GameCaptureMode => "game capture hook safe list all games off opengl direct3d game_capture",
            Self::GameCaptureSmallWindows => "small windows floating f11 aspect game_capture_small_windows",
            Self::GameCaptureApps => "allowed games safe list allowlist executables javaw minecraft game_capture_apps",
            Self::OpenGlMode => "opengl transfer fast gpu compatible pbo interop opengl_capture_mode",
            Self::GamePriority => "game priority cpu gpu scheduling preemption game_priority",
            Self::Hotkeys => "hotkeys shortcuts keybinds save_replay record pause replay",
            Self::HotkeySounds => "hotkey sounds volume mute audio preview custom mp4 replay saved buffer recording started stopped",
        }
    }
}

const GENERAL_ITEMS: [SettingItem; 7] = [
    SettingItem::OutputFolder,
    SettingItem::AutoReplay,
    SettingItem::ReplaySeconds,
    SettingItem::FlashHud,
    SettingItem::ToastNotifications,
    SettingItem::AppUpdates,
    SettingItem::AutoUpdate,
];
const SOURCE_ITEMS: [SettingItem; 4] = [
    SettingItem::SourcePicker,
    SettingItem::RegionPicker,
    SettingItem::Cursor,
    SettingItem::Stretch169,
];
const VIDEO_ITEMS: [SettingItem; 9] = [
    SettingItem::Resolution,
    SettingItem::Fps,
    SettingItem::Codec,
    SettingItem::EncoderBackend,
    SettingItem::EncoderPreset,
    SettingItem::EncoderGpu,
    SettingItem::Quality,
    SettingItem::KeyframeInterval,
    SettingItem::Cfr,
];
const AUDIO_ITEMS: [SettingItem; 3] = [
    SettingItem::SystemAudio,
    SettingItem::Microphone,
    SettingItem::AudioTracks,
];
const GAME_CAPTURE_ITEMS: [SettingItem; 5] = [
    SettingItem::GameCaptureMode,
    SettingItem::GameCaptureSmallWindows,
    SettingItem::GameCaptureApps,
    SettingItem::OpenGlMode,
    SettingItem::GamePriority,
];
const HOTKEYS_ITEMS: [SettingItem; 2] = [SettingItem::Hotkeys, SettingItem::HotkeySounds];

pub fn items_for_tab(tab: NavTab) -> &'static [SettingItem] {
    match tab {
        NavTab::Uploads => &[SettingItem::Uploads],
        NavTab::General => &GENERAL_ITEMS,
        NavTab::Source => &SOURCE_ITEMS,
        NavTab::Video => &VIDEO_ITEMS,
        NavTab::Audio => &AUDIO_ITEMS,
        NavTab::GameCapture => &GAME_CAPTURE_ITEMS,
        NavTab::Hotkeys => &HOTKEYS_ITEMS,
    }
}

pub fn search_items(query: &str) -> Vec<SettingItem> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    [
        items_for_tab(NavTab::Uploads),
        GENERAL_ITEMS.as_slice(),
        SOURCE_ITEMS.as_slice(),
        VIDEO_ITEMS.as_slice(),
        AUDIO_ITEMS.as_slice(),
        GAME_CAPTURE_ITEMS.as_slice(),
        HOTKEYS_ITEMS.as_slice(),
    ]
    .into_iter()
    .flatten()
    .copied()
    .filter(|item| {
        let hay = item.search_haystack();
        words.iter().all(|w| hay.contains(w))
    })
    .collect()
}

pub struct PageView<'a> {
    pub sharing: &'a super::sharing::Panel,
    pub uploads: &'a [crate::uploads::Row],
    pub config: &'a Config,
    pub probe_report: &'a EncoderProbeReport,
    pub recording_locked: bool,
    pub active_tab: NavTab,
    pub source_mode: SourceTabMode,
    pub monitors: &'a [MonitorInfo],
    pub windows: &'a [WindowInfo],
    pub playback_devices: &'a [AudioDeviceInfo],
    pub mic_devices: &'a [AudioDeviceInfo],
    pub focused_text: Option<TextKey>,
    pub caret_visible: bool,
    pub search_box: &'a TextBoxState,
    pub replay_sec_box: &'a TextBoxState,
    pub fps_box: &'a TextBoxState,
    pub bitrate_box: &'a TextBoxState,
    pub reg_x_box: &'a TextBoxState,
    pub reg_y_box: &'a TextBoxState,
    pub reg_w_box: &'a TextBoxState,
    pub reg_h_box: &'a TextBoxState,
    pub win_filter_box: &'a TextBoxState,
    pub win_match_box: &'a TextBoxState,
    pub app_add_box: &'a TextBoxState,
    pub game_scan: Option<&'a (usize, DetectedGamesReport)>,
    pub capturing_hotkey: Option<HotkeySlot>,
    pub open_dropdown: Option<(DropdownId, D2D_RECT_F)>,
    pub active_slider: Option<SliderId>,
    pub hovered_id: Option<u64>,
    pub scroll_y: f32,
    pub banner: Option<&'a (String, bool)>,
    pub update: &'a super::UpdateUiState,
    pub update_banner_dismissed: bool,
    pub toggle_anim: &'a dyn Fn(u64, bool) -> f32,
}

pub struct LayoutResult {
    pub hits: Vec<HitBox>,
    pub max_scroll_y: f32,
    pub viewport_height: f32,
    pub scroll_track: Option<D2D_RECT_F>,
    pub dropdown_rect: Option<D2D_RECT_F>,
    pub focused_text_rect: Option<(TextKey, D2D_RECT_F, f32)>,
}

pub fn render_ui(r: &mut Renderer, p: &Palette, view: &PageView<'_>) -> LayoutResult {
    let (win_w, win_h) = r.dip_size();
    let mut hits = Vec::new();
    let mut next_id = 1u64;
    let mut focused_text_rect = None;

    // Sidebar
    let side_w = 196.0;
    let side_rect = rect(0.0, 0.0, side_w, win_h);
    r.fill_rect(side_rect, p.sidebar_bg);
    r.draw_line(side_w - 0.5, 0.0, side_w - 0.5, win_h, p.divider, 1.0);

    // Search box in sidebar
    let search_rect = rect(14.0, 14.0, side_w - 28.0, 32.0);
    let search_id = next_id;
    next_id += 1;
    draw_text_box(
        r,
        p,
        search_rect,
        view.search_box,
        "Search (Ctrl+F)",
        view.focused_text == Some(TextKey::Search),
        view.hovered_id == Some(search_id),
        true,
        view.caret_visible,
        Some(IconKind::Search),
    );
    if view.focused_text == Some(TextKey::Search) {
        focused_text_rect = Some((TextKey::Search, search_rect, 28.0));
    }
    hits.push(HitBox {
        id: search_id,
        rect: search_rect,
        action: UiAction::FocusText(TextKey::Search),
        cursor: CursorKind::IBeam,
        enabled: true,
    });
    if !view.search_box.text.is_empty() {
        let clr_rect = rect(search_rect.right - 24.0, search_rect.top + 5.0, 20.0, 22.0);
        let clr_id = next_id;
        next_id += 1;
        let clr_fg = if view.hovered_id == Some(clr_id) { p.text_primary } else { p.text_muted };
        draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::Close, inset(clr_rect, 4.0, 5.0), clr_fg);
        hits.push(HitBox {
            id: clr_id,
            rect: clr_rect,
            action: UiAction::ClearSearch,
            cursor: CursorKind::Hand,
            enabled: true,
        });
    }

    // Nav tabs
    let searching = !view.search_box.text.trim().is_empty();
    let mut nav_y = 60.0;
    for tab in NavTab::ALL {
        let id = next_id;
        next_id += 1;
        let item_rect = rect(10.0, nav_y, side_w - 20.0, 34.0);
        let selected = !searching && view.active_tab == tab;
        let hovered = view.hovered_id == Some(id);
        if selected {
            r.fill_round(item_rect, 6.0, p.selection);
            r.fill_round(rect(item_rect.left + 2.0, item_rect.top + 8.0, 3.0, 18.0), 1.5, p.focus);
        } else if hovered {
            r.fill_round(item_rect, 6.0, with_alpha(p.control_hover, 0.65));
        }

        let icon_fg = if selected { p.focus } else { p.text_secondary };
        let text_fg = if selected { p.text_primary } else { p.text_secondary };
        draw_icon(
            &r.ctx,
            &r.brush,
            &r.stroke,
            IconKind::Tab(tab),
            rect(item_rect.left + 12.0, item_rect.top + 9.0, 16.0, 16.0),
            icon_fg,
        );
        r.draw_text(
            tab.label(),
            if selected { TextKind::NavSelected } else { TextKind::Nav },
            rect(item_rect.left + 36.0, item_rect.top, side_w - 50.0, 34.0),
            text_fg,
            true,
        );

        hits.push(HitBox {
            id,
            rect: item_rect,
            action: UiAction::SelectTab(tab),
            cursor: CursorKind::Hand,
            enabled: true,
        });
        nav_y += 38.0;
    }

    // Content header
    let content_x = side_w + 24.0;
    let content_w = (win_w - side_w - 48.0).max(260.0);
    let page_title = if searching { "Search Results" } else { view.active_tab.label() };
    r.draw_text(page_title, TextKind::Title, rect(content_x, 14.0, content_w, 34.0), p.text_primary, true);

    let mut clip_top = 56.0;
    if !view.update_banner_dismissed
        && let Some((msg, can_install, install_label)) = update_prompt_banner(view.update)
    {
        let u_r = rect(content_x, clip_top, content_w, 40.0);
        r.fill_round(u_r, 8.0, p.accent_soft);
        r.stroke_round(u_r, 8.0, p.accent, 1.3);

        let x_r = rect(u_r.right - 30.0, u_r.top + 8.0, 22.0, 24.0);
        let xid = alloc_id(&mut next_id);
        let x_fg = if view.hovered_id == Some(xid) { p.text_primary } else { p.text_muted };
        draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::Close, inset(x_r, 5.0, 6.0), x_fg);
        hits.push(HitBox { id: xid, rect: x_r, action: UiAction::DismissUpdateBanner, cursor: CursorKind::Hand, enabled: true });

        let btn_w = 104.0;
        let btn_r = rect(x_r.left - btn_w - 8.0, u_r.top + 6.0, btn_w, 28.0);
        let bid = alloc_id(&mut next_id);
        draw_button(r, p, btn_r, install_label, ButtonStyle::Primary, view.hovered_id == Some(bid), can_install, None);
        hits.push(HitBox { id: bid, rect: btn_r, action: UiAction::InstallUpdateNow, cursor: CursorKind::Hand, enabled: can_install });

        r.draw_text(
            &msg,
            TextKind::Small,
            rect(u_r.left + 12.0, u_r.top, (btn_r.left - u_r.left - 20.0).max(80.0), 40.0),
            p.text_primary,
            true,
        );
        clip_top += 48.0;
    }
    if view.recording_locked && view.active_tab != NavTab::Uploads {
        let warn_r = rect(content_x, clip_top, content_w, 30.0);
        r.fill_round(warn_r, 6.0, p.warning_bg);
        r.draw_text(
            "Recording active. Video, audio, and source settings unlock once stopped.",
            TextKind::Small,
            rect(warn_r.left + 12.0, warn_r.top, content_w - 24.0, 30.0),
            p.warning_fg,
            true,
        );
        clip_top += 38.0;
    } else if let Some((msg, is_err)) = view.banner {
        let banner_r = rect(content_x, clip_top, content_w, 30.0);
        r.fill_round(banner_r, 6.0, if *is_err { p.danger_soft } else { p.accent_soft });
        r.draw_text(
            msg,
            TextKind::Small,
            rect(banner_r.left + 12.0, banner_r.top, content_w - 24.0, 30.0),
            if *is_err { p.danger } else { p.accent_text },
            true,
        );
        clip_top += 38.0;
    }

    let content_clip = rect(side_w + 1.0, clip_top, (win_w - side_w - 1.0).max(100.0), (win_h - clip_top - 10.0).max(80.0));
    r.push_clip(content_clip);

    let items: Vec<SettingItem> = if searching {
        search_items(&view.search_box.text)
    } else {
        items_for_tab(view.active_tab).to_vec()
    };

    let mut y = clip_top + 4.0 - view.scroll_y;
    let start_y = y;

    if searching && items.is_empty() {
        r.draw_text(
            "No matching settings found.",
            TextKind::Center,
            rect(content_x, clip_top + 40.0, content_w, 40.0),
            p.text_muted,
            false,
        );
    } else {
        for item in items {
            if searching {
                r.draw_text(
                    item.tab().label(),
                    TextKind::Small,
                    rect(content_x + 2.0, y, content_w, 18.0),
                    p.accent_text,
                    true,
                );
                y += 20.0;
            }
            let h = draw_setting_item(
                r,
                p,
                view,
                item,
                rect(content_x, y, content_w, 0.0),
                &mut hits,
                &mut next_id,
                &mut focused_text_rect,
            );
            y += h + 10.0;
        }
    }

    let total_h = (y - start_y).max(0.0);
    let view_h = (content_clip.bottom - content_clip.top).max(1.0);
    let max_scroll_y = (total_h - view_h + 12.0).max(0.0);

    // Subtle scrollbar inside clip
    let mut scroll_track = None;
    if max_scroll_y > 0.0 {
        let track = rect(win_w - 11.0, content_clip.top + 4.0, 5.0, (view_h - 8.0).max(20.0));
        let frac = (view_h / (total_h + 12.0)).clamp(0.12, 1.0);
        let thumb_h = ((track.bottom - track.top) * frac).max(28.0);
        let travel = (track.bottom - track.top - thumb_h).max(1.0);
        let thumb_y = track.top + travel * (view.scroll_y / max_scroll_y).clamp(0.0, 1.0);
        r.fill_round(rect(track.left, thumb_y, 5.0, thumb_h), 2.5, with_alpha(p.text_muted, 0.45));
        scroll_track = Some(rect(win_w - 16.0, track.top, 16.0, track.bottom - track.top));
    }

    r.pop_clip();

    // Filter out hitboxes clipped outside viewport before drawing portal overlays
    for hit in &mut hits {
        if hit.rect.top >= side_rect.top && hit.rect.left < side_w {
            continue;
        }
        hit.rect.top = hit.rect.top.max(content_clip.top);
        hit.rect.bottom = hit.rect.bottom.min(content_clip.bottom);
        if hit.rect.bottom <= hit.rect.top {
            hit.enabled = false;
            hit.rect = D2D_RECT_F::default();
        }
    }

    // Floating portal dropdown rendered last above clip
    let dropdown_rect = view.open_dropdown.map(|(dd, anchor)| {
        draw_dropdown_portal(r, p, view, dd, anchor, win_h, &mut hits, &mut next_id)
    });

    LayoutResult {
        hits,
        max_scroll_y,
        viewport_height: view_h,
        scroll_track,
        dropdown_rect,
        focused_text_rect,
    }
}

fn draw_setting_item(
    r: &mut Renderer,
    p: &Palette,
    v: &PageView<'_>,
    item: SettingItem,
    origin: D2D_RECT_F,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
    focused_rect: &mut Option<(TextKey, D2D_RECT_F, f32)>,
) -> f32 {
    let x = origin.left;
    let y = origin.top;
    let w = origin.right - origin.left;
    let unlocked = !v.recording_locked;

    match item {
        SettingItem::Uploads => super::sharing::draw(r, p, v, origin, hits, next_id, focused_rect),
        SettingItem::OutputFolder => {
            let h = measure_setting_card_height(r, w, "Save Folder", "Where saved replay clips and recordings are stored.", 180.0) + 38.0;
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Save Folder", "Where saved replay clips and recordings are stored.", 180.0, true);

            let open_r = rect(card.right - 72.0, card.top + 14.0, 56.0, 30.0);
            let open_id = alloc_id(next_id);
            draw_button(r, p, open_r, "Open", ButtonStyle::Secondary, v.hovered_id == Some(open_id), true, None);
            hits.push(HitBox { id: open_id, rect: open_r, action: UiAction::OpenOutputDir, cursor: CursorKind::Hand, enabled: true });

            let browse_r = rect(open_r.left - 106.0, card.top + 14.0, 98.0, 30.0);
            let browse_id = alloc_id(next_id);
            draw_button(r, p, browse_r, "Browse...", ButtonStyle::Secondary, v.hovered_id == Some(browse_id), true, Some(IconKind::Folder));
            hits.push(HitBox { id: browse_id, rect: browse_r, action: UiAction::BrowseOutputDir, cursor: CursorKind::Hand, enabled: true });

            let path_r = rect(card.left + 16.0, card.bottom - 38.0, w - 32.0, 26.0);
            r.fill_round(path_r, 5.0, p.control_bg);
            r.draw_text(&v.config.output_dir.to_string_lossy(), TextKind::Small, inset(path_r, 10.0, 0.0), p.text_secondary, true);
            h
        }
        SettingItem::AutoReplay => draw_toggle_card(
            r, p, x, y, w,
            "Start Replay on Launch",
            "Starts the instant replay buffer as soon as SlimFrames opens.",
            v.config.auto_replay, true, UiAction::ToggleAutoReplay, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::ReplaySeconds => {
            let desc = "How many recent seconds stay ready in RAM (5 to 600). Higher values use more memory.";
            let h = measure_setting_card_height(r, w, "Replay Buffer Length", desc, 256.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Replay Buffer Length", desc, 256.0, true);

            let box_y = card.top + (h - 28.0) * 0.5;
            r.draw_text("s", TextKind::Small, rect(card.right - 24.0, box_y, 12.0, 28.0), p.text_muted, true);
            let sec_r = rect(card.right - 82.0, box_y, 54.0, 28.0);
            let sid_box = alloc_id(next_id);
            draw_text_box(
                r,
                p,
                sec_r,
                v.replay_sec_box,
                "30",
                v.focused_text == Some(TextKey::ReplaySeconds),
                v.hovered_id == Some(sid_box),
                true,
                v.caret_visible,
                None,
            );
            if v.focused_text == Some(TextKey::ReplaySeconds) {
                *focused_rect = Some((TextKey::ReplaySeconds, sec_r, 10.0));
            }
            hits.push(HitBox { id: sid_box, rect: sec_r, action: UiAction::FocusText(TextKey::ReplaySeconds), cursor: CursorKind::IBeam, enabled: true });

            let track = rect(card.right - 246.0, card.top + (h - 22.0) * 0.5, 154.0, 22.0);
            let id = alloc_id(next_id);
            let t = (v.config.replay_seconds.saturating_sub(5)) as f32 / 595.0;
            draw_slider(r, p, track, t, v.hovered_id == Some(id), v.active_slider == Some(SliderId::ReplaySeconds), true);
            hits.push(HitBox { id, rect: inset(track, -4.0, -4.0), action: UiAction::StartSlider(SliderId::ReplaySeconds, track), cursor: CursorKind::Hand, enabled: true });
            h
        }
        SettingItem::FlashHud => draw_toggle_card(
            r, p, x, y, w,
            "On-Screen Status Pill",
            "Shows a compact pill when clips save or recording toggles (hidden from captures).",
            v.config.flash_hud, true, UiAction::ToggleFlashHud, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::ToastNotifications => draw_toggle_card(
            r, p, x, y, w,
            "Windows Notifications",
            "Sends Windows Action Center banners when clips or recordings finish saving.",
            v.config.toast_notifications, true, UiAction::ToggleToast, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::AppUpdates => {
            let (desc, btn_label, btn_style, action, btn_enabled) = update_card_info(v.update);
            let h = measure_setting_card_height(r, w, "App Updates", &desc, 148.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "App Updates", &desc, 148.0, true);
            let btn_r = rect(card.right - 134.0, card.top + (h - 30.0) * 0.5, 118.0, 30.0);
            let bid = alloc_id(next_id);
            draw_button(r, p, btn_r, &btn_label, btn_style, v.hovered_id == Some(bid), btn_enabled, None);
            hits.push(HitBox { id: bid, rect: btn_r, action, cursor: CursorKind::Hand, enabled: btn_enabled });
            h
        }
        SettingItem::AutoUpdate => draw_toggle_card(
            r, p, x, y, w,
            "Automatic Updates",
            "Automatically downloads and installs new releases from GitHub on startup and while running.",
            v.config.auto_update, true, UiAction::ToggleAutoUpdate, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::SourcePicker => {
            let mut cy = y;
            // Card header and Display/Window switcher
            let hdr_h = 62.0;
            let hdr_card = rect(x, cy, w, hdr_h);
            draw_card_frame(r, p, hdr_card, false, false);
            draw_setting_card_text(r, p, hdr_card, "Capture Target", "Choose a display or specific window to record.", 190.0, unlocked);

            let disp_mode = v.source_mode == SourceTabMode::Display;
            let seg = rect(hdr_card.right - 186.0, hdr_card.top + 15.0, 170.0, 32.0);
            draw_two_pill(
                r, p, seg,
                ("Display", disp_mode, UiAction::SetSourceKindDisplay),
                ("Window", !disp_mode, UiAction::SetSourceKindWindow),
                unlocked, v.hovered_id, hits, next_id,
            );
            cy += hdr_h + 10.0;

            if disp_mode {
                let diag = rect(x, cy, w, 134.0);
                draw_monitor_diagram(r, p, v.monitors, &v.config.source, diag, v.hovered_id, unlocked, hits, next_id);
                cy += 144.0;

                let is_primary_selected = matches!(v.config.source, SourceTarget::PrimaryMonitor | SourceTarget::Monitor { index: 0 });
                if is_primary_selected {
                    let follow_auto = matches!(v.config.source, SourceTarget::PrimaryMonitor);
                    let fh = draw_toggle_card(
                        r, p, x, cy, w,
                        "Follow Windows Primary Display",
                        "Automatically follows whichever monitor Windows sets as primary.",
                        follow_auto, unlocked, UiAction::ToggleFollowPrimary, v.hovered_id, v.toggle_anim, hits, next_id,
                    );
                    cy += fh;
                } else {
                    let ref_h = 54.0;
                    let ref_card = rect(x, cy, w, ref_h);
                    draw_card_frame(r, p, ref_card, false, false);
                    draw_setting_card_text(r, p, ref_card, "Refresh Displays", "Re-scan connected displays and refresh rates.", 110.0, unlocked);
                    let btn_r = rect(ref_card.right - 102.0, ref_card.top + 12.0, 86.0, 30.0);
                    let bid = alloc_id(next_id);
                    draw_button(r, p, btn_r, "Refresh", ButtonStyle::Secondary, v.hovered_id == Some(bid), unlocked, None);
                    hits.push(HitBox { id: bid, rect: btn_r, action: UiAction::RefreshSources, cursor: CursorKind::Hand, enabled: unlocked });
                    cy += ref_h;
                }
            } else {
                let needle = match &v.config.source {
                    SourceTarget::Window { title_contains } => title_contains.as_str(),
                    _ => "",
                };
                let wh = draw_window_picker(
                    r, p, v.windows, v.win_filter_box, v.win_match_box,
                    v.focused_text, v.caret_visible, needle,
                    rect(x, cy, w, 0.0), v.hovered_id, unlocked, hits, next_id,
                );
                if v.focused_text == Some(TextKey::WindowFilter) {
                    *focused_rect = Some((TextKey::WindowFilter, rect(x, cy, w - 218.0, 32.0), 28.0));
                } else if v.focused_text == Some(TextKey::WindowTitleMatch) {
                    let match_y = cy + wh - 58.0;
                    *focused_rect = Some((TextKey::WindowTitleMatch, rect(x + w - 242.0, match_y + 13.0, 226.0, 32.0), 10.0));
                }
                cy += wh;
            }
            cy - y
        }
        SettingItem::RegionPicker => {
            let desc = match v.config.region {
                Some(reg) => format!("Cropped to {}x{} at ({}, {}).", reg.width, reg.height, reg.x, reg.y),
                None => "Recording the full chosen display or window.".to_owned(),
            };
            let h = 104.0;
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Recording Region", &desc, 226.0, unlocked);

            let clr_r = rect(card.right - 76.0, card.top + 14.0, 60.0, 30.0);
            let clr_id = alloc_id(next_id);
            let can_clear = unlocked && v.config.region.is_some();
            draw_button(r, p, clr_r, "Clear", ButtonStyle::Secondary, v.hovered_id == Some(clr_id), can_clear, None);
            hits.push(HitBox { id: clr_id, rect: clr_r, action: UiAction::ClearRegion, cursor: CursorKind::Hand, enabled: can_clear });

            let pick_r = rect(clr_r.left - 138.0, card.top + 14.0, 130.0, 30.0);
            let pick_id = alloc_id(next_id);
            draw_button(r, p, pick_r, "Select Region...", ButtonStyle::Primary, v.hovered_id == Some(pick_id), unlocked, Some(IconKind::Crosshair));
            hits.push(HitBox { id: pick_id, rect: pick_r, action: UiAction::SelectRegionVisual, cursor: CursorKind::Hand, enabled: unlocked });

            // Numeric X / Y / Width / Height boxes
            let fields = [
                ("X", TextKey::RegionX, v.reg_x_box),
                ("Y", TextKey::RegionY, v.reg_y_box),
                ("W", TextKey::RegionW, v.reg_w_box),
                ("H", TextKey::RegionH, v.reg_h_box),
            ];
            let step = ((w - 32.0) / 4.0).min(104.0);
            let box_w = (step - 24.0).clamp(52.0, 74.0);
            let mut fx = card.left + 16.0;
            let fy = card.bottom - 38.0;
            for (lbl, key, bx) in fields {
                r.draw_text(lbl, TextKind::Small, rect(fx, fy, 18.0, 26.0), p.text_muted, true);
                let br = rect(fx + 18.0, fy, box_w, 26.0);
                let bid = alloc_id(next_id);
                draw_text_box(r, p, br, bx, "-", v.focused_text == Some(key), v.hovered_id == Some(bid), unlocked, v.caret_visible, None);
                if v.focused_text == Some(key) {
                    *focused_rect = Some((key, br, 10.0));
                }
                hits.push(HitBox { id: bid, rect: br, action: UiAction::FocusText(key), cursor: CursorKind::IBeam, enabled: unlocked });
                fx += step;
            }
            h
        }
        SettingItem::Cursor => draw_toggle_card(
            r, p, x, y, w,
            "Show Mouse Cursor",
            "Draws the pointer in recorded video. Automatically hidden when games lock the camera.",
            v.config.cursor, unlocked, UiAction::ToggleCursor, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::Stretch169 => draw_toggle_card(
            r, p, x, y, w,
            "Stretch Narrow Screens to 16:9",
            "Stretches narrower sources such as 4:3 or portrait to fill a 16:9 widescreen video.",
            v.config.stretch_16_9, unlocked, UiAction::ToggleStretch169, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::Resolution => {
            let desc = "Maximum output height. Scales larger screens down without blurring smaller windows upward.";
            let h = measure_setting_card_height(r, w, "Output Resolution", desc, 256.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Output Resolution", desc, 256.0, unlocked);
            let ctrl_y = card.top + (h - 30.0) * 0.5;
            draw_pill_row(
                r, p, rect(card.right - 246.0, ctrl_y, 230.0, 30.0),
                &[
                    ("Native", v.config.resolution == Resolution::Native, true, UiAction::SetResolution(Resolution::Native)),
                    ("1440p", v.config.resolution == Resolution::P1440, true, UiAction::SetResolution(Resolution::P1440)),
                    ("1080p", v.config.resolution == Resolution::P1080, true, UiAction::SetResolution(Resolution::P1080)),
                    ("720p", v.config.resolution == Resolution::P720, true, UiAction::SetResolution(Resolution::P720)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::Fps => {
            let desc = "Target frames per second (1 to 240). 60 looks smooth for games.";
            let h = measure_setting_card_height(r, w, "Frame Rate (FPS)", desc, 262.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Frame Rate (FPS)", desc, 262.0, unlocked);

            let ctrl_y = card.top + (h - 30.0) * 0.5;
            draw_pill_row(
                r, p, rect(card.right - 252.0, ctrl_y, 174.0, 30.0),
                &[
                    ("30", v.config.fps == 30, true, UiAction::SetFpsPreset(30)),
                    ("60", v.config.fps == 60, true, UiAction::SetFpsPreset(60)),
                    ("120", v.config.fps == 120, true, UiAction::SetFpsPreset(120)),
                    ("144", v.config.fps == 144, true, UiAction::SetFpsPreset(144)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );

            let fps_r = rect(card.right - 70.0, ctrl_y, 54.0, 30.0);
            let fid = alloc_id(next_id);
            draw_text_box(r, p, fps_r, v.fps_box, "60", v.focused_text == Some(TextKey::Fps), v.hovered_id == Some(fid), unlocked, v.caret_visible, None);
            if v.focused_text == Some(TextKey::Fps) {
                *focused_rect = Some((TextKey::Fps, fps_r, 10.0));
            }
            hits.push(HitBox { id: fid, rect: fps_r, action: UiAction::FocusText(TextKey::Fps), cursor: CursorKind::IBeam, enabled: unlocked });
            h
        }
        SettingItem::Codec => {
            let desc = "H.264 plays everywhere with crash recovery. HEVC and AV1 need a hardware GPU encoder.";
            let h = measure_setting_card_height(r, w, "Video Codec", desc, 240.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Video Codec", desc, 240.0, unlocked);
            draw_pill_row(
                r, p, rect(card.right - 230.0, card.top + (h - 30.0) * 0.5, 214.0, 30.0),
                &[
                    ("H.264", v.config.codec == VideoCodec::H264, true, UiAction::SetCodec(VideoCodec::H264)),
                    ("HEVC", v.config.codec == VideoCodec::HEVC, v.probe_report.codecs.hevc, UiAction::SetCodec(VideoCodec::HEVC)),
                    ("AV1", v.config.codec == VideoCodec::AV1, v.probe_report.codecs.av1, UiAction::SetCodec(VideoCodec::AV1)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::EncoderBackend => {
            let desc = if v.probe_report.ready {
                format!("Detected {} ({})", v.probe_report.active_adapter_name, v.probe_report.active_backend.label())
            } else {
                String::from("Detecting graphics hardware and hardware encoders...")
            };
            let stacked = w < 520.0;
            let text_h = measure_setting_card_height(r, w, "Encoder Backend", &desc, if stacked { 0.0 } else { 294.0 });
            let h = text_h + if stacked { 38.0 } else { 0.0 };
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Encoder Backend", &desc, if stacked { 0.0 } else { 294.0 }, unlocked);
            let pills_r = if stacked {
                rect(card.left + 16.0, card.top + text_h - 4.0, (w - 32.0).min(300.0), 30.0)
            } else {
                rect(card.right - 284.0, card.top + (text_h - 30.0) * 0.5, 268.0, 30.0)
            };
            let nv_ok = !v.probe_report.ready || v.probe_report.has_nvidia || v.config.encoder_backend == EncoderBackend::Nvenc;
            let amf_ok = !v.probe_report.ready || v.probe_report.has_amd || v.config.encoder_backend == EncoderBackend::Amf;
            let qsv_ok = !v.probe_report.ready || v.probe_report.has_intel || v.config.encoder_backend == EncoderBackend::Qsv;
            draw_pill_row(
                r, p, pills_r,
                &[
                    ("Auto", v.config.encoder_backend == EncoderBackend::Auto, true, UiAction::SetEncoderBackend(EncoderBackend::Auto)),
                    ("NVENC", v.config.encoder_backend == EncoderBackend::Nvenc, nv_ok, UiAction::SetEncoderBackend(EncoderBackend::Nvenc)),
                    ("AMF", v.config.encoder_backend == EncoderBackend::Amf, amf_ok, UiAction::SetEncoderBackend(EncoderBackend::Amf)),
                    ("QSV", v.config.encoder_backend == EncoderBackend::Qsv, qsv_ok, UiAction::SetEncoderBackend(EncoderBackend::Qsv)),
                    ("MF", v.config.encoder_backend == EncoderBackend::Mf, true, UiAction::SetEncoderBackend(EncoderBackend::Mf)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::EncoderPreset => {
            let desc = "Balances encoding speed against compression detail. Balanced fits most live recordings.";
            let h = measure_setting_card_height(r, w, "Encoder Preset", desc, 240.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Encoder Preset", desc, 240.0, unlocked);
            draw_pill_row(
                r, p, rect(card.right - 230.0, card.top + (h - 30.0) * 0.5, 214.0, 30.0),
                &[
                    ("Fast", v.config.encoder_preset == EncoderPreset::Fast, true, UiAction::SetEncoderPreset(EncoderPreset::Fast)),
                    ("Balanced", v.config.encoder_preset == EncoderPreset::Balanced, true, UiAction::SetEncoderPreset(EncoderPreset::Balanced)),
                    ("Quality", v.config.encoder_preset == EncoderPreset::Quality, true, UiAction::SetEncoderPreset(EncoderPreset::Quality)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::EncoderGpu => {
            let desc = if !v.probe_report.ready {
                String::from("Routes encoding to the capture GPU or a dedicated GPU on multi-GPU systems.")
            } else if v.probe_report.has_multi_gpu {
                match &v.probe_report.dedicated_adapter_name {
                    Some(name) => format!("Dedicated GPU available ({name}). Auto stays zero-copy unless needed."),
                    None => String::from("Multi-GPU detected. Auto keeps encoding zero-copy on the capture GPU."),
                }
            } else {
                String::from("Single GPU detected, zero-copy encoding always runs on the primary adapter.")
            };
            let h = measure_setting_card_height(r, w, "GPU Routing", &desc, 240.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "GPU Routing", &desc, 240.0, unlocked);
            let multi_ok = !v.probe_report.ready || v.probe_report.has_multi_gpu;
            draw_pill_row(
                r, p, rect(card.right - 230.0, card.top + (h - 30.0) * 0.5, 214.0, 30.0),
                &[
                    ("Auto", v.config.encoder_gpu == GpuPreference::Auto, true, UiAction::SetEncoderGpu(GpuPreference::Auto)),
                    ("Display", v.config.encoder_gpu == GpuPreference::Display, multi_ok || v.config.encoder_gpu == GpuPreference::Display, UiAction::SetEncoderGpu(GpuPreference::Display)),
                    ("Dedicated", v.config.encoder_gpu == GpuPreference::Dedicated, multi_ok || v.config.encoder_gpu == GpuPreference::Dedicated, UiAction::SetEncoderGpu(GpuPreference::Dedicated)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::Quality => {
            let hint = v.config.effective_bitrate_hint();
            let stacked = w < 520.0;
            let text_h = measure_setting_card_height(r, w, "Quality & Rate Control", &hint, if stacked { 0.0 } else { 286.0 });
            let extra_sub = match v.config.quality {
                Quality::Cqp(_) | Quality::BitrateKbps(_) => 44.0,
                _ => 0.0,
            };
            let h = text_h + if stacked { 38.0 } else { 0.0 } + extra_sub;
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Quality & Rate Control", &hint, if stacked { 0.0 } else { 286.0 }, unlocked);

            let mode = match v.config.quality {
                Quality::Low => QualityModeChoice::Low,
                Quality::Medium => QualityModeChoice::Medium,
                Quality::High => QualityModeChoice::High,
                Quality::Cqp(_) => QualityModeChoice::Cqp,
                Quality::BitrateKbps(_) => QualityModeChoice::Bitrate,
            };
            let pills_r = if stacked {
                rect(card.left + 16.0, card.top + text_h - 4.0, (w - 32.0).min(300.0), 30.0)
            } else {
                rect(card.right - 276.0, card.top + (text_h - 30.0) * 0.5, 260.0, 30.0)
            };
            draw_pill_row(
                r, p, pills_r,
                &[
                    ("Low", mode == QualityModeChoice::Low, true, UiAction::SetQualityMode(QualityModeChoice::Low)),
                    ("Med", mode == QualityModeChoice::Medium, true, UiAction::SetQualityMode(QualityModeChoice::Medium)),
                    ("High", mode == QualityModeChoice::High, true, UiAction::SetQualityMode(QualityModeChoice::High)),
                    ("CQP", mode == QualityModeChoice::Cqp, true, UiAction::SetQualityMode(QualityModeChoice::Cqp)),
                    ("Bitrate", mode == QualityModeChoice::Bitrate, true, UiAction::SetQualityMode(QualityModeChoice::Bitrate)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );

            match v.config.quality {
                Quality::Cqp(qp) => {
                    let row_y = card.bottom - 38.0;
                    draw_pill_row(
                        r, p, rect(card.left + 16.0, row_y, 174.0, 26.0),
                        &[
                            ("18", qp == 18, true, UiAction::SetCqpPreset(18)),
                            ("23", qp == 23, true, UiAction::SetCqpPreset(23)),
                            ("28", qp == 28, true, UiAction::SetCqpPreset(28)),
                        ],
                        unlocked, v.hovered_id, hits, next_id,
                    );
                    let track = rect(card.left + 206.0, row_y + 2.0, (w - 278.0).max(80.0), 22.0);
                    let sid = alloc_id(next_id);
                    let t = (qp.saturating_sub(1)) as f32 / 50.0;
                    draw_slider(r, p, track, t, v.hovered_id == Some(sid), v.active_slider == Some(SliderId::Cqp), unlocked);
                    hits.push(HitBox { id: sid, rect: inset(track, -4.0, -4.0), action: UiAction::StartSlider(SliderId::Cqp, track), cursor: CursorKind::Hand, enabled: unlocked });
                    r.draw_text(&format!("QP {qp}"), TextKind::SmallRight, rect(card.right - 64.0, row_y, 48.0, 26.0), p.accent_text, true);
                }
                Quality::BitrateKbps(_) => {
                    let row_y = card.bottom - 40.0;
                    r.draw_text("Target Bitrate (500 to 150000 kbps)", TextKind::Desc, rect(card.left + 16.0, row_y + 4.0, 240.0, 22.0), p.text_secondary, true);
                    let br = rect(card.right - 136.0, row_y, 92.0, 28.0);
                    let bid = alloc_id(next_id);
                    draw_text_box(r, p, br, v.bitrate_box, "15000", v.focused_text == Some(TextKey::Bitrate), v.hovered_id == Some(bid), unlocked, v.caret_visible, None);
                    if v.focused_text == Some(TextKey::Bitrate) {
                        *focused_rect = Some((TextKey::Bitrate, br, 10.0));
                    }
                    hits.push(HitBox { id: bid, rect: br, action: UiAction::FocusText(TextKey::Bitrate), cursor: CursorKind::IBeam, enabled: unlocked });
                    r.draw_text("kbps", TextKind::Small, rect(br.right + 6.0, row_y + 2.0, 34.0, 24.0), p.text_muted, true);
                }
                _ => {}
            }
            h
        }
        SettingItem::KeyframeInterval => {
            let desc = "Seconds between seek keyframes. 1s makes scrubbing snappier, 2s compresses slightly better.";
            let h = measure_setting_card_height(r, w, "Keyframe Interval", desc, 130.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Keyframe Interval", desc, 130.0, unlocked);
            draw_two_pill(
                r, p, rect(card.right - 122.0, card.top + (h - 30.0) * 0.5, 106.0, 30.0),
                ("1s", v.config.keyframe_interval == 1, UiAction::SetKeyframe(1)),
                ("2s", v.config.keyframe_interval != 1, UiAction::SetKeyframe(2)),
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::Cfr => draw_toggle_card(
            r, p, x, y, w,
            "Constant Frame Rate (CFR)",
            "Repeats duplicate frames for strict editor sync. Leave off on weaker PCs to skip wasted GPU work.",
            v.config.cfr, unlocked, UiAction::ToggleCfr, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::SystemAudio => draw_audio_device_card(
            r, p, x, y, w,
            "Desktop Audio",
            if v.config.system_device.is_some() {
                "Single-device capture mutes hotkey sounds."
            } else if audio::sounds_suppressed() {
                "Using Windows Default. Process exclusion is unavailable."
            } else {
                "Records all playback devices except audio from SlimFrames."
            },
            v.config.system_audio,
            v.config.system_device.as_deref(),
            &v.playback_devices,
            v.config.system_volume,
            DropdownId::SystemAudioDevice,
            SliderId::SystemVolume,
            UiAction::ToggleSystemAudio,
            unlocked, v, hits, next_id,
        ),
        SettingItem::Microphone => draw_audio_device_card(
            r, p, x, y, w,
            "Microphone",
            "Records raw microphone input without noise gate or suppression.",
            v.config.mic,
            v.config.mic_device.as_deref(),
            &v.mic_devices,
            v.config.mic_volume,
            DropdownId::MicDevice,
            SliderId::MicVolume,
            UiAction::ToggleMic,
            unlocked, v, hits, next_id,
        ),
        SettingItem::AudioTracks => {
            let desc = "How desktop and microphone audio are arranged inside MP4 files.";
            let h = measure_setting_card_height(r, w, "MP4 Audio Track Layout", desc, 270.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "MP4 Audio Track Layout", desc, 270.0, unlocked);
            draw_pill_row(
                r, p, rect(card.right - 262.0, card.top + (h - 30.0) * 0.5, 246.0, 30.0),
                &[
                    ("Mixed", v.config.audio_tracks == AudioTracks::Mixed, true, UiAction::SetAudioTracks(AudioTracks::Mixed)),
                    ("Separate", v.config.audio_tracks == AudioTracks::Separate, true, UiAction::SetAudioTracks(AudioTracks::Separate)),
                    ("Both (3)", v.config.audio_tracks == AudioTracks::MixedAndSeparate, true, UiAction::SetAudioTracks(AudioTracks::MixedAndSeparate)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::GameCaptureMode => {
            let desc = "Enables direct capture for eligible games. Auto can use desktop capture to reduce stutter.";
            let h = measure_setting_card_height(r, w, "Fast Game Capture", desc, 254.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Fast Game Capture", desc, 254.0, unlocked);
            draw_pill_row(
                r, p, rect(card.right - 246.0, card.top + (h - 30.0) * 0.5, 230.0, 30.0),
                &[
                    ("Safe List", v.config.game_capture == GameCaptureMode::SafeList, true, UiAction::SetGameCapture(GameCaptureMode::SafeList)),
                    ("All Games", v.config.game_capture == GameCaptureMode::AllGames, true, UiAction::SetGameCapture(GameCaptureMode::AllGames)),
                    ("Off", v.config.game_capture == GameCaptureMode::Off, true, UiAction::SetGameCapture(GameCaptureMode::Off)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::GameCaptureSmallWindows => {
            let can_toggle = unlocked && v.config.game_capture != GameCaptureMode::Off;
            draw_toggle_card(
                r, p, x, y, w,
                "Keep Fast Capture in Small Windows",
                "Keeps game capture active with clean aspect-fit black bars instead of switching to screen capture.",
                v.config.game_capture_small_windows, can_toggle, UiAction::ToggleSmallWindows, v.hovered_id, v.toggle_anim, hits, next_id,
            )
        }
        SettingItem::GameCaptureApps => {
            let safe_enabled = unlocked && v.config.game_capture == GameCaptureMode::SafeList;
            let apps = &v.config.game_capture_apps;
            let desc = "Executables hooked automatically during monitor capture in Safe List mode.";
            let hdr_h = measure_setting_card_height(r, w, "Allowed Safe List Apps", desc, 248.0);
            let mut chips_rows = 1usize;
            let mut cx = 0.0f32;
            let avail_w = (w - 32.0).max(160.0);
            for app in apps {
                let cw = r.measure_text(app, TextKind::Small, 220.0).0 + 36.0;
                if cx > 0.0 && cx + cw > avail_w {
                    chips_rows += 1;
                    cx = 0.0;
                }
                cx += cw + 8.0;
            }

            let scan_texts: Option<(String, Option<String>)> = v.game_scan.map(|(added, report)| {
                let safe_msg = if *added > 0 {
                    format!(
                        "Added {} safe game{} ({} detected).",
                        added,
                        if *added == 1 { "" } else { "s" },
                        report.safe.len()
                    )
                } else if !report.safe.is_empty() {
                    format!(
                        "{} safe game{} detected (already listed).",
                        report.safe.len(),
                        if report.safe.len() == 1 { "" } else { "s" }
                    )
                } else {
                    "No new safe games detected running or in Steam, Epic, or Minecraft.".to_owned()
                };
                let unsafe_msg = if report.unsafe_games.is_empty() {
                    None
                } else {
                    let list: Vec<String> = report
                        .unsafe_games
                        .iter()
                        .map(|g| match &g.reason {
                            Some(rsn) => format!("{} ({rsn})", g.name),
                            None => g.name.clone(),
                        })
                        .collect();
                    Some(format!("Unsafe to hook (anti-cheat): {}", list.join(", ")))
                };
                (safe_msg, unsafe_msg)
            });

            let notice_text_w = (w - 64.0).max(160.0);
            let notice_h = if let Some((safe_msg, unsafe_msg)) = &scan_texts {
                let (_, sh) = r.measure_text(safe_msg, TextKind::Small, notice_text_w);
                let uh = if let Some(u) = unsafe_msg {
                    r.measure_text(u, TextKind::Small, notice_text_w).1 + 4.0
                } else {
                    0.0
                };
                sh + uh + 20.0
            } else {
                0.0
            };
            let notice_gap = if notice_h > 0.0 { notice_h + 8.0 } else { 0.0 };

            let h = hdr_h + 2.0 + chips_rows as f32 * 32.0 + notice_gap + 40.0;
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "Allowed Safe List Apps", desc, 248.0, safe_enabled);

            let btn_y = card.top + (hdr_h - 28.0) * 0.5;
            let pick_r = rect(card.right - 126.0, btn_y, 110.0, 28.0);
            let pid = alloc_id(next_id);
            draw_button(r, p, pick_r, "Pick Open App", ButtonStyle::Secondary, v.hovered_id == Some(pid), safe_enabled, None);
            hits.push(HitBox { id: pid, rect: pick_r, action: UiAction::OpenDropdown(DropdownId::AddRunningApp, pick_r), cursor: CursorKind::Hand, enabled: safe_enabled });

            let detect_r = rect(pick_r.left - 108.0, btn_y, 100.0, 28.0);
            let did = alloc_id(next_id);
            draw_button(r, p, detect_r, "Auto-Detect", ButtonStyle::Secondary, v.hovered_id == Some(did), safe_enabled, None);
            hits.push(HitBox { id: did, rect: detect_r, action: UiAction::AutoDetectGames, cursor: CursorKind::Hand, enabled: safe_enabled });

            // Render chips
            let mut px = card.left + 16.0;
            let mut py = card.top + hdr_h + 2.0;
            for (idx, app) in apps.iter().enumerate() {
                let cw = (r.measure_text(app, TextKind::Small, 200.0).0 + 34.0).min(avail_w);
                if px > card.left + 16.0 && px + cw > card.right - 16.0 {
                    px = card.left + 16.0;
                    py += 32.0;
                }
                let chip = rect(px, py, cw, 26.0);
                let cid = alloc_id(next_id);
                let hovered = v.hovered_id == Some(cid);
                r.fill_round(chip, 13.0, if hovered && safe_enabled { p.control_hover } else { p.control_bg });
                r.stroke_round(chip, 13.0, p.control_border, 1.0);
                r.draw_text(app, TextKind::Small, rect(chip.left + 10.0, chip.top, cw - 28.0, 26.0), if safe_enabled { p.text_primary } else { p.text_muted }, true);
                draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::Close, rect(chip.right - 20.0, chip.top + 7.0, 12.0, 12.0), if hovered { p.danger } else { p.text_muted });
                hits.push(HitBox { id: cid, rect: chip, action: UiAction::RemoveGameApp(idx), cursor: CursorKind::Hand, enabled: safe_enabled });
                px += cw + 8.0;
            }

            if let Some((safe_msg, unsafe_msg)) = scan_texts {
                let ny = card.top + hdr_h + 2.0 + chips_rows as f32 * 32.0;
                let nr = rect(card.left + 16.0, ny, w - 32.0, notice_h);
                let has_unsafe = unsafe_msg.is_some();
                r.fill_round(nr, 6.0, if has_unsafe { p.warning_bg } else { p.accent_soft });
                let (_, sh) = r.measure_text(&safe_msg, TextKind::Small, notice_text_w);
                r.draw_text(
                    &safe_msg,
                    TextKind::Small,
                    rect(nr.left + 10.0, nr.top + 8.0, notice_text_w, sh + 2.0),
                    if has_unsafe { p.text_primary } else { p.accent_text },
                    false,
                );
                if let Some(u) = unsafe_msg {
                    let (_, uh) = r.measure_text(&u, TextKind::Small, notice_text_w);
                    r.draw_text(
                        &u,
                        TextKind::Small,
                        rect(nr.left + 10.0, nr.top + 12.0 + sh, notice_text_w, uh + 2.0),
                        p.warning_fg,
                        false,
                    );
                }
                let x_r = rect(nr.right - 24.0, nr.top + 6.0, 18.0, 18.0);
                let xid = alloc_id(next_id);
                let x_fg = if v.hovered_id == Some(xid) { p.text_primary } else { p.text_muted };
                draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::Close, inset(x_r, 3.0, 3.0), x_fg);
                hits.push(HitBox { id: xid, rect: x_r, action: UiAction::DismissGameScan, cursor: CursorKind::Hand, enabled: true });
            }

            // Add input row
            let add_y = card.bottom - 38.0;
            let add_btn_r = rect(card.right - 74.0, add_y, 58.0, 28.0);
            let bid = alloc_id(next_id);
            draw_button(r, p, add_btn_r, "Add", ButtonStyle::Secondary, v.hovered_id == Some(bid), safe_enabled, None);
            hits.push(HitBox { id: bid, rect: add_btn_r, action: UiAction::AddGameAppSubmit, cursor: CursorKind::Hand, enabled: safe_enabled });

            let input_r = rect(card.left + 16.0, add_y, (add_btn_r.left - card.left - 24.0).max(120.0), 28.0);
            let iid = alloc_id(next_id);
            draw_text_box(r, p, input_r, v.app_add_box, "Add executable (e.g. game.exe)...", v.focused_text == Some(TextKey::GameAppAdd), v.hovered_id == Some(iid), safe_enabled, v.caret_visible, None);
            if v.focused_text == Some(TextKey::GameAppAdd) {
                *focused_rect = Some((TextKey::GameAppAdd, input_r, 10.0));
            }
            hits.push(HitBox { id: iid, rect: input_r, action: UiAction::FocusText(TextKey::GameAppAdd), cursor: CursorKind::IBeam, enabled: safe_enabled });
            h
        }
        SettingItem::OpenGlMode => {
            let desc = "Auto uses desktop capture for Java on Intel HD, UHD or Iris in game-first monitor mode.";
            let h = measure_setting_card_height(r, w, "OpenGL Transfer Method", desc, 240.0);
            let card = rect(x, y, w, h);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(r, p, card, "OpenGL Transfer Method", desc, 240.0, unlocked);
            draw_pill_row(
                r, p, rect(card.right - 230.0, card.top + (h - 30.0) * 0.5, 214.0, 30.0),
                &[
                    ("Auto", v.config.opengl_capture_mode == OpenGlCaptureMode::Auto, true, UiAction::SetOpenGlMode(OpenGlCaptureMode::Auto)),
                    ("Fast GPU", v.config.opengl_capture_mode == OpenGlCaptureMode::FastGpu, true, UiAction::SetOpenGlMode(OpenGlCaptureMode::FastGpu)),
                    ("Compat", v.config.opengl_capture_mode == OpenGlCaptureMode::Compatible, true, UiAction::SetOpenGlMode(OpenGlCaptureMode::Compatible)),
                ],
                unlocked, v.hovered_id, hits, next_id,
            );
            h
        }
        SettingItem::GamePriority => draw_toggle_card(
            r, p, x, y, w,
            "Game Priority",
            "Keeps normal capture priority and buffers brief slowdowns to protect replay smoothness.",
            v.config.game_priority, unlocked, UiAction::ToggleGamePriority, v.hovered_id, v.toggle_anim, hits, next_id,
        ),
        SettingItem::Hotkeys => {
            let slots = [
                (HotkeySlot::SaveReplay, "Save Replay", "Saves the rolling RAM replay buffer to MP4.", v.config.hotkeys.save_replay.as_deref()),
                (HotkeySlot::Record, "Start / Stop Recording", "Begins or stops a full MP4 recording.", v.config.hotkeys.record.as_deref()),
                (HotkeySlot::Pause, "Pause / Resume Recording", "Pauses or resumes an active recording.", v.config.hotkeys.pause.as_deref()),
                (HotkeySlot::Replay, "Toggle Replay Buffer", "Starts or stops the background replay buffer.", v.config.hotkeys.replay.as_deref()),
            ];
            let mut cy = y;
            for (slot, title, desc, val) in slots {
                let row_h = 58.0;
                let card = rect(x, cy, w, row_h);
                draw_card_frame(r, p, card, false, false);
                draw_setting_card_text(r, p, card, title, desc, 204.0, true);

                let clr_r = rect(card.right - 42.0, card.top + 14.0, 26.0, 30.0);
                let clr_id = alloc_id(next_id);
                let has_key = val.is_some();
                draw_button(r, p, clr_r, "", ButtonStyle::Subtle, v.hovered_id == Some(clr_id), has_key, None);
                draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::Close, inset(clr_r, 7.0, 9.0), if has_key { p.text_secondary } else { with_alpha(p.text_muted, 0.35) });
                hits.push(HitBox { id: clr_id, rect: clr_r, action: UiAction::ClearHotkey(slot), cursor: CursorKind::Hand, enabled: has_key });

                let capturing = v.capturing_hotkey == Some(slot);
                let key_r = rect(clr_r.left - 144.0, card.top + 14.0, 138.0, 30.0);
                let kid = alloc_id(next_id);
                let hovered = v.hovered_id == Some(kid);
                let bg = if capturing { p.accent_soft } else if hovered { p.control_hover } else { p.control_bg };
                let border = if capturing { p.accent } else if hovered { p.text_muted } else { p.control_border };
                r.fill_round(key_r, 6.0, bg);
                r.stroke_round(key_r, 6.0, border, if capturing { 1.4 } else { 1.0 });
                let label = if capturing { "Press keys..." } else { val.unwrap_or("Unassigned") };
                let fg = if capturing { p.accent_text } else if has_key { p.text_primary } else { p.text_muted };
                r.draw_text(label, TextKind::Mono, key_r, fg, true);
                hits.push(HitBox { id: kid, rect: key_r, action: UiAction::StartHotkeyCapture(slot), cursor: CursorKind::Hand, enabled: true });

                cy += row_h + 8.0;
            }
            let rst_r = rect(x + w - 122.0, cy + 2.0, 122.0, 30.0);
            let rid = alloc_id(next_id);
            draw_button(r, p, rst_r, "Reset Defaults", ButtonStyle::Secondary, v.hovered_id == Some(rid), true, None);
            hits.push(HitBox { id: rid, rect: rst_r, action: UiAction::ResetDefaultHotkeys, cursor: CursorKind::Hand, enabled: true });
            cy + 34.0 - y
        }
        SettingItem::HotkeySounds => {
            let sounds = &v.config.sounds;
            let card = rect(x, y, w, 64.0);
            draw_card_frame(r, p, card, false, false);
            r.draw_text("Hotkey sounds", TextKind::Label, rect(x + 16.0, y + 10.0, 132.0, 22.0), p.text_primary, true);
            let track = rect(x + 152.0, y + 9.0, w - 218.0, 22.0);
            let id = alloc_id(next_id);
            let slider = SliderId::SoundVolume;
            draw_slider(r, p, track, f32::from(sounds.volume) / 100.0, v.hovered_id == Some(id), v.active_slider == Some(slider), true);
            hits.push(HitBox { id, rect: inset(track, -4.0, -4.0), action: UiAction::StartSlider(slider, track), cursor: CursorKind::Hand, enabled: true });
            let volume = if sounds.volume == 0 { "Muted".to_owned() } else { format!("{}%", sounds.volume) };
            r.draw_text(&volume, TextKind::SmallRight, rect(card.right - 60.0, y + 8.0, 44.0, 24.0), p.accent_text, true);
            let suppressed = audio::sounds_suppressed();
            let hint = if suppressed {
                "Sounds are muted during single-device capture."
            } else {
                "Choose an MP4, M4A, MP3 or WAV. Plays up to 5 seconds."
            };
            r.draw_text(hint, TextKind::Desc,
                rect(x + 16.0, y + 35.0, w - 32.0, 23.0), p.text_secondary, true);

            let mut cy = card.bottom + 8.0;
            for (sound, label) in [
                (Sound::ReplaySaved, "Replay saved"),
                (Sound::RecordingStarted, "Recording started"),
                (Sound::RecordingStopped, "Recording stopped"),
                (Sound::BufferStarted, "Buffer started"),
                (Sound::BufferStopped, "Buffer stopped"),
            ] {
                let row = rect(x, cy, w, 54.0);
                draw_card_frame(r, p, row, false, false);
                let custom = sounds.custom.get(&sound);
                let name = custom.and_then(|path| path.file_name()).and_then(|s| s.to_str()).unwrap_or("Default");
                r.draw_text(label, TextKind::Label, rect(x + 16.0, cy + 8.0, w - 248.0, 20.0), p.text_primary, true);
                r.draw_text(name, TextKind::Small, rect(x + 16.0, cy + 27.0, w - 248.0, 18.0), p.text_secondary, true);
                let mut left = row.right - 224.0;
                for (text, width, action, enabled, style) in [
                    ("Preview", 70.0, UiAction::PreviewSound(sound), sounds.volume > 0 && !suppressed, ButtonStyle::Secondary),
                    ("Browse...", 76.0, UiAction::BrowseSound(sound), true, ButtonStyle::Secondary),
                    ("Reset", 54.0, UiAction::ResetSound(sound), custom.is_some(), ButtonStyle::Subtle),
                ] {
                    let bounds = rect(left, cy + 12.0, width, 30.0);
                    let id = alloc_id(next_id);
                    draw_button(r, p, bounds, text, style, v.hovered_id == Some(id), enabled, None);
                    hits.push(HitBox { id, rect: bounds, action, cursor: CursorKind::Hand, enabled });
                    left += width + 6.0;
                }
                cy = row.bottom + 8.0;
            }
            cy - 8.0 - y
        }
    }
}

fn draw_audio_device_card(
    r: &Renderer,
    p: &Palette,
    x: f32,
    y: f32,
    w: f32,
    title: &str,
    desc: &str,
    active: bool,
    selected_id: Option<&str>,
    devices: &[AudioDeviceInfo],
    volume: f32,
    dd: DropdownId,
    slider: SliderId,
    toggle_action: UiAction,
    unlocked: bool,
    v: &PageView<'_>,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) -> f32 {
    let h = 104.0;
    let card = rect(x, y, w, h);
    draw_card_frame(r, p, card, false, false);
    draw_setting_card_text(r, p, card, title, desc, 64.0, unlocked);

    let tid = alloc_id(next_id);
    let tr = rect(card.right - 56.0, card.top + 16.0, 40.0, 22.0);
    draw_toggle(r, p, tr, (v.toggle_anim)(tid, active), v.hovered_id == Some(tid), unlocked);
    hits.push(HitBox { id: tid, rect: tr, action: toggle_action, cursor: CursorKind::Hand, enabled: unlocked });

    let ctrl_enabled = unlocked && active;
    let row_y = card.bottom - 40.0;
    let dd_w = (w - 246.0).clamp(150.0, 290.0);
    let dd_r = rect(card.left + 16.0, row_y, dd_w, 28.0);
    let dd_name = match selected_id {
        None if dd == DropdownId::SystemAudioDevice => "All outputs".to_owned(),
        Some(audio::FOLLOW_DEFAULT) if dd == DropdownId::SystemAudioDevice => "Windows Default".to_owned(),
        None => "Windows Default".to_owned(),
        Some(id) => devices
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "Unavailable saved device".to_owned()),
    };
    let did = alloc_id(next_id);
    let is_open = v.open_dropdown.is_some_and(|(o, _)| o == dd);
    draw_dropdown_button(r, p, dd_r, &dd_name, is_open, v.hovered_id == Some(did), ctrl_enabled);
    hits.push(HitBox { id: did, rect: dd_r, action: UiAction::OpenDropdown(dd, dd_r), cursor: CursorKind::Hand, enabled: ctrl_enabled });

    let track = rect(dd_r.right + 16.0, row_y + 3.0, (card.right - 66.0 - (dd_r.right + 16.0)).max(80.0), 22.0);
    let sid = alloc_id(next_id);
    draw_slider(r, p, track, (volume / 2.0).clamp(0.0, 1.0), v.hovered_id == Some(sid), v.active_slider == Some(slider), ctrl_enabled);
    hits.push(HitBox { id: sid, rect: inset(track, -4.0, -4.0), action: UiAction::StartSlider(slider, track), cursor: CursorKind::Hand, enabled: ctrl_enabled });

    let pct = (volume * 100.0).round() as u32;
    r.draw_text(&format!("{pct}%"), TextKind::SmallRight, rect(card.right - 60.0, row_y + 2.0, 44.0, 24.0), if ctrl_enabled { p.accent_text } else { p.text_muted }, true);
    h
}

pub(super) fn draw_toggle_card(
    r: &Renderer,
    p: &Palette,
    x: f32,
    y: f32,
    w: f32,
    title: &str,
    desc: &str,
    checked: bool,
    enabled: bool,
    action: UiAction,
    hovered_id: Option<u64>,
    toggle_anim: &dyn Fn(u64, bool) -> f32,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) -> f32 {
    let h = measure_setting_card_height(r, w, title, desc, 64.0);
    let card = rect(x, y, w, h);
    draw_card_frame(r, p, card, false, false);
    draw_setting_card_text(r, p, card, title, desc, 64.0, enabled);

    let tid = alloc_id(next_id);
    let tr = rect(card.right - 56.0, card.top + (h - 22.0) * 0.5, 40.0, 22.0);
    draw_toggle(r, p, tr, toggle_anim(tid, checked), hovered_id == Some(tid), enabled);
    hits.push(HitBox { id: tid, rect: tr, action, cursor: CursorKind::Hand, enabled });
    h
}

fn draw_two_pill(
    r: &Renderer,
    p: &Palette,
    bounds: D2D_RECT_F,
    a: (&str, bool, UiAction),
    b: (&str, bool, UiAction),
    enabled: bool,
    hovered_id: Option<u64>,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) {
    draw_pill_row(r, p, bounds, &[(a.0, a.1, true, a.2), (b.0, b.1, true, b.2)], enabled, hovered_id, hits, next_id);
}

pub(super) fn draw_pill_row(
    r: &Renderer,
    p: &Palette,
    bounds: D2D_RECT_F,
    items: &[(&str, bool, bool, UiAction)],
    group_enabled: bool,
    hovered_id: Option<u64>,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) {
    r.fill_round(bounds, 6.0, p.control_bg);
    r.stroke_round(bounds, 6.0, p.control_border, 1.0);
    let count = items.len().max(1) as f32;
    let pad = 2.0;
    let item_w = ((bounds.right - bounds.left - pad * 2.0) / count).max(12.0);

    for (i, (label, selected, item_enabled, action)) in items.iter().enumerate() {
        let ir = rect(bounds.left + pad + i as f32 * item_w, bounds.top + pad, item_w, bounds.bottom - bounds.top - pad * 2.0);
        let id = alloc_id(next_id);
        let enabled = group_enabled && *item_enabled;
        let hovered = hovered_id == Some(id);
        if *selected {
            r.fill_round(ir, 5.0, if group_enabled { p.accent } else { with_alpha(p.accent, 0.45) });
        } else if hovered && enabled {
            r.fill_round(ir, 5.0, p.control_hover);
        }
        let fg = if *selected {
            p.accent_fg
        } else if enabled {
            p.text_primary
        } else {
            p.text_muted
        };
        r.draw_text(label, if *selected { TextKind::CenterBold } else { TextKind::Center }, ir, fg, true);
        hits.push(HitBox { id, rect: ir, action: action.clone(), cursor: CursorKind::Hand, enabled });
    }
}

fn draw_dropdown_portal(
    r: &Renderer,
    p: &Palette,
    v: &PageView<'_>,
    dd: DropdownId,
    anchor: D2D_RECT_F,
    win_h: f32,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) -> D2D_RECT_F {
    let items: Vec<(String, bool)> = match dd {
        DropdownId::SystemAudioDevice => {
            let mut list = vec![
                ("All outputs".to_owned(), v.config.system_device.is_none()),
                ("Windows Default".to_owned(), v.config.system_device.as_deref() == Some(audio::FOLLOW_DEFAULT)),
            ];
            for d in v.playback_devices {
                list.push((d.name.clone(), v.config.system_device.as_deref() == Some(d.id.as_str())));
            }
            list
        }
        DropdownId::MicDevice => {
            let mut list = vec![("Windows Default".to_owned(), v.config.mic_device.is_none())];
            for d in v.mic_devices {
                list.push((d.name.clone(), v.config.mic_device.as_deref() == Some(d.id.as_str())));
            }
            list
        }
        DropdownId::AddRunningApp => {
            let mut exes: Vec<String> = v.windows.iter().map(|w| w.exe.clone()).filter(|e| !e.is_empty()).collect();
            exes.sort_by_key(|a| a.to_ascii_lowercase());
            exes.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            if exes.is_empty() {
                vec![("No open apps detected".to_owned(), false)]
            } else {
                exes.into_iter()
                    .map(|e| {
                        let added = v.config.game_capture_apps.iter().any(|a| a.eq_ignore_ascii_case(&e));
                        (e, added)
                    })
                    .collect()
            }
        }
    };

    let row_h = 30.0;
    let max_rows = items.len().min(8);
    let pop_h = max_rows as f32 * row_h + 8.0;
    let pop_w = (anchor.right - anchor.left).max(210.0);
    let pop_x = anchor.left.min((r.dip_size().0 - pop_w - 12.0).max(12.0));
    let pop_y = if anchor.bottom + 4.0 + pop_h <= win_h - 10.0 {
        anchor.bottom + 4.0
    } else {
        (anchor.top - 4.0 - pop_h).max(10.0)
    };
    let pop = rect(pop_x, pop_y, pop_w, pop_h);
    r.fill_round(pop, 8.0, p.popup_bg);
    r.stroke_round(pop, 8.0, p.control_border, 1.0);

    let mut ry = pop.top + 4.0;
    for (idx, (label, active)) in items.into_iter().take(8).enumerate() {
        let item_r = rect(pop.left + 4.0, ry, pop_w - 8.0, row_h);
        let id = alloc_id(next_id);
        let hovered = v.hovered_id == Some(id);
        if hovered {
            r.fill_round(item_r, 5.0, p.control_hover);
        } else if active {
            r.fill_round(item_r, 5.0, p.selection);
        }
        r.draw_text(&label, TextKind::Small, rect(item_r.left + 10.0, item_r.top, pop_w - 38.0, row_h), if active { p.focus } else { p.text_primary }, true);
        if active {
            draw_icon(&r.ctx, &r.brush, &r.stroke, IconKind::Check, rect(item_r.right - 22.0, item_r.top + 9.0, 12.0, 12.0), p.focus);
        }
        let clickable = !(dd == DropdownId::AddRunningApp && label == "No open apps detected");
        hits.push(HitBox {
            id,
            rect: item_r,
            action: UiAction::PickDropdownItem(dd, idx),
            cursor: CursorKind::Hand,
            enabled: clickable,
        });
        ry += row_h;
    }
    pop
}

fn update_prompt_banner(update: &super::UpdateUiState) -> Option<(String, bool, &'static str)> {
    match &update.stage {
        super::UpdateStage::Available { tag, countdown_secs } => {
            let msg = match countdown_secs {
                Some(s) => format!("SlimFrames {tag} is ready (installing in {s}s)."),
                None => format!("Update available for SlimFrames ({tag}, current v{}).", update.current_version),
            };
            Some((msg, true, "Update Now"))
        }
        super::UpdateStage::Downloading { tag } => Some((format!("Downloading SlimFrames {tag} from GitHub..."), false, "Downloading...")),
        super::UpdateStage::WaitingForRecording { tag } => Some((format!("SlimFrames {tag} downloaded. Installs when recording stops."), false, "Waiting...")),
        super::UpdateStage::Installing { tag } => Some((format!("Installing SlimFrames {tag}..."), false, "Installing...")),
        _ => None,
    }
}

fn update_card_info(update: &super::UpdateUiState) -> (String, String, ButtonStyle, UiAction, bool) {
    let cur = &update.current_version;
    match &update.stage {
        super::UpdateStage::Idle => (
            format!("Current version v{cur}. Update checks remain enabled automatically."),
            "Check Now".into(),
            ButtonStyle::Secondary,
            UiAction::CheckForUpdates,
            true,
        ),
        super::UpdateStage::Checking => (
            format!("Current version v{cur}. Checking GitHub for new releases..."),
            "Checking...".into(),
            ButtonStyle::Secondary,
            UiAction::CheckForUpdates,
            false,
        ),
        super::UpdateStage::UpToDate => (
            format!("SlimFrames v{cur} is up to date. Update checks remain enabled."),
            "Check Now".into(),
            ButtonStyle::Secondary,
            UiAction::CheckForUpdates,
            true,
        ),
        super::UpdateStage::Available { tag, countdown_secs } => {
            let msg = match countdown_secs {
                Some(s) => format!("Current v{cur}. New release {tag} ready (installing in {s}s)."),
                None => format!("Current v{cur}. New release {tag} is available on GitHub."),
            };
            (msg, format!("Update {tag}"), ButtonStyle::Primary, UiAction::InstallUpdateNow, true)
        }
        super::UpdateStage::Downloading { tag } => (
            format!("Current v{cur}. Downloading and verifying {tag}..."),
            "Downloading...".into(),
            ButtonStyle::Primary,
            UiAction::InstallUpdateNow,
            false,
        ),
        super::UpdateStage::WaitingForRecording { tag } => (
            format!("Current v{cur}. {tag} is ready and will install once recording stops."),
            "Waiting...".into(),
            ButtonStyle::Secondary,
            UiAction::InstallUpdateNow,
            false,
        ),
        super::UpdateStage::Installing { tag } => (
            format!("Current v{cur}. Installing {tag} and restarting..."),
            "Installing...".into(),
            ButtonStyle::Primary,
            UiAction::InstallUpdateNow,
            false,
        ),
        super::UpdateStage::Error { message } => (
            format!("Current v{cur}. Update check failed ({message})."),
            "Retry Check".into(),
            ButtonStyle::Secondary,
            UiAction::CheckForUpdates,
            true,
        ),
    }
}

pub(super) fn alloc_id(next_id: &mut u64) -> u64 {
    let id = *next_id;
    *next_id += 1;
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_plain_english_and_json_field_names() {
        assert!(search_items("cqp").contains(&SettingItem::Quality));
        assert!(search_items("minecraft").contains(&SettingItem::GameCaptureApps));
        assert!(search_items("crop").contains(&SettingItem::RegionPicker));
        assert!(search_items("wasapi").contains(&SettingItem::SystemAudio));
        assert!(search_items("hotkey").contains(&SettingItem::Hotkeys));
        assert!(search_items("intel_fast_encode").contains(&SettingItem::EncoderBackend));
        assert!(search_items("nvenc").contains(&SettingItem::EncoderBackend));
        assert!(search_items("encoder_preset").contains(&SettingItem::EncoderPreset));
        assert!(search_items("encoder_gpu").contains(&SettingItem::EncoderGpu));
        assert!(search_items("auto_update").contains(&SettingItem::AutoUpdate));
        assert!(search_items("github").contains(&SettingItem::AppUpdates));
    }
}
