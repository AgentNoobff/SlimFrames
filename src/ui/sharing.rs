//! Auto Upload settings, clickable services list, and Uploads history with Explorer thumbnails.
use super::{
    UiEvent, WindowState,
    pages::{PageView, alloc_id, draw_pill_row, draw_toggle_card},
    renderer::{Renderer, TextKind},
    theme::{Palette, rgb, rgba, with_alpha},
    widgets::*,
};
use crate::uploads::{self, Selection, Settings};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::{Path, PathBuf},
    sync::mpsc,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, SIZE, WPARAM},
    Graphics::{
        Direct2D::Common::D2D_RECT_F,
        Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS,
            DeleteDC, DeleteObject, GetDIBits, GetObjectW, HBITMAP,
        },
    },
    System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
    UI::{
        Shell::{
            IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
            SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY, ShellExecuteW,
        },
        WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL},
    },
};
use windows::core::{HSTRING, w};

pub(super) const WM_APP_THUMB: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 12;

const THUMB_PX_W: u32 = 272;
const THUMB_PX_H: u32 = 152;
const THUMB_RADIUS_DIP: f32 = 6.0;
const SERVICES: [(&str, &str); 8] = [
    ("SAVEDLY", "https://savedly.net"),
    ("Scuttled", "https://scuttled.net"),
    ("OkFile", "https://www.okfile.com"),
    ("Catbox", "https://catbox.moe"),
    ("Gofile", "https://gofile.io"),
    ("Filebin", "https://filebin.net"),
    ("Tmpfiles", "https://tmpfiles.org"),
    ("PixelVault", "https://pixelvault.dev"),
];

#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub enum Field {
    Endpoint,
    Bucket,
    Region,
    Access,
    Secret,
    Prefix,
    Delivery,
}
use Field::*;
const FIELDS: [Field; 7] = [Endpoint, Bucket, Region, Access, Secret, Prefix, Delivery];
impl Field {
    fn private(self) -> bool {
        matches!(self, Access | Secret)
    }
    fn stored(self, s: &Settings) -> bool {
        match self {
            Access => s.access.is_set(),
            Secret => s.secret.is_set(),
            _ => false,
        }
    }
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Endpoint => ("Endpoint", "https://<account>.r2.cloudflarestorage.com"),
            Bucket => ("Bucket", "Bucket name"),
            Region => ("Region", "auto for R2"),
            Access => ("Access key ID", "S3 access key ID"),
            Secret => ("Secret access key", "S3 secret access key"),
            Prefix => ("Key prefix", "Optional folder"),
            Delivery => ("Public delivery URL", "https://clips.example.com"),
        }
    }
    fn plain(self, s: &mut Settings) -> Option<&mut String> {
        Some(match self {
            Endpoint => &mut s.endpoint,
            Bucket => &mut s.bucket,
            Region => &mut s.region,
            Prefix => &mut s.prefix,
            Delivery => &mut s.delivery,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub enum Action {
    ShowSettings(bool),
    Page(usize),
    Choose(Selection),
    Replays,
    Recordings,
    Clipboard,
    PathStyle,
    Presign,
    Clear(Field),
    Test,
    Cancel(u64),
    Copy(u64),
    Play(u64),
    Open(u64),
    OpenUrl(&'static str),
}

type ThumbResult = (PathBuf, Option<(u32, u32, Vec<u8>)>);

#[derive(Default)]
pub(super) struct Panel {
    pub fields: [TextBoxState; FIELDS.len()],
    show_settings: bool,
    page: usize,
    hwnd: Cell<isize>,
    thumbs_pending: RefCell<HashSet<PathBuf>>,
    thumb_tx: RefCell<Option<mpsc::Sender<PathBuf>>>,
    thumb_rx: RefCell<Option<mpsc::Receiver<ThumbResult>>>,
}

impl Panel {
    pub fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.set(hwnd.0 as isize);
    }

    pub fn sync(&mut self, s: &Settings, focus: Option<TextKey>) {
        let mut values = s.clone();
        for f in FIELDS {
            if focus != Some(TextKey::Upload(f))
                && let Some(value) = f.plain(&mut values)
            {
                self.fields[f as usize].set(std::mem::take(value))
            }
        }
    }

    pub fn drain_thumbs(&self, renderer: &mut Renderer) {
        let rx_ref = self.thumb_rx.borrow();
        let Some(rx) = rx_ref.as_ref() else {
            return;
        };
        let mut pending = self.thumbs_pending.borrow_mut();
        while let Ok((path, data)) = rx.try_recv() {
            pending.remove(&path);
            renderer.insert_thumb(path, data);
        }
    }

    fn request_thumb(&self, path: &Path) {
        let mut pending = self.thumbs_pending.borrow_mut();
        if pending.contains(path) {
            return;
        }
        if self.thumb_tx.borrow().is_none() {
            let hwnd = self.hwnd.get();
            let (req_tx, req_rx) = mpsc::channel::<PathBuf>();
            let (res_tx, res_rx) = mpsc::channel::<ThumbResult>();
            let spawned = std::thread::Builder::new()
                .name("clip-thumbs".into())
                .spawn(move || {
                    let com_ok =
                        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
                    for path in req_rx {
                        let thumb = load_explorer_thumbnail(&path, THUMB_PX_W, THUMB_PX_H);
                        if res_tx.send((path, thumb)).is_err() {
                            break;
                        }
                        if hwnd != 0 {
                            let _ = unsafe {
                                PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_THUMB, WPARAM(0), LPARAM(0))
                            };
                        }
                    }
                    if com_ok {
                        unsafe { CoUninitialize() };
                    }
                });
            if spawned.is_err() {
                return;
            }
            *self.thumb_tx.borrow_mut() = Some(req_tx);
            *self.thumb_rx.borrow_mut() = Some(res_rx);
        }
        if let Some(tx) = self.thumb_tx.borrow().as_ref()
            && tx.send(path.to_path_buf()).is_ok()
        {
            pending.insert(path.to_path_buf());
        }
    }
}

fn open_url(hwnd: HWND, url: &str) -> bool {
    url.starts_with("https://")
        && unsafe {
            ShellExecuteW(
                Some(hwnd),
                w!("open"),
                &HSTRING::from(url),
                None,
                None,
                SW_SHOWNORMAL,
            )
        }
        .0 as usize
            > 32
}

fn open_local(hwnd: HWND, path: &Path) -> bool {
    path.is_absolute()
        && path.extension().is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
        && path.is_file()
        && unsafe {
            ShellExecuteW(
                Some(hwnd),
                w!("open"),
                &HSTRING::from(path.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        }
        .0 as usize
            > 32
}

impl WindowState {
    pub(super) fn commit_upload(&mut self, f: Field) {
        let bx = &mut self.sharing.fields[f as usize];
        let s = &mut self.draft.uploads;
        let value = bx.text.trim();
        if let Some(field) = f.plain(s) {
            if value == *field {
                return;
            }
            if value.len() > 1024 || (matches!(f, Endpoint | Delivery) && value.contains(['?', '#', '@'])) {
                bx.set(field.clone());
                self.show_banner("Use a URL without credentials, query or fragment", true);
                return;
            }
            *field = value.into();
        } else {
            if value.is_empty() {
                return;
            }
            let ok = match f {
                Access => s.access.set(value),
                Secret => s.secret.set(value),
                _ => false,
            };
            bx.set("");
            if !ok {
                self.show_banner("Could not protect credential with Windows DPAPI", true);
                return;
            }
        }
        self.emit_apply_now()
    }
    pub(super) fn upload_action(&mut self, action: Action) {
        self.set_focus(None);
        let s = &mut self.draft.uploads;
        match action {
            Action::ShowSettings(show_settings) => {
                self.sharing.show_settings = show_settings;
                self.sharing.page = 0;
                self.scroll_to(0.0);
                return;
            }
            Action::Page(page) => {
                self.sharing.page = page;
                self.scroll_to(0.0);
                return;
            }
            Action::Choose(p) => {
                if s.provider == Selection::NeedsChoice {
                    s.replays = false;
                    s.recordings = false;
                }
                s.provider = p;
            }
            Action::Replays if s.provider != Selection::NeedsChoice => s.replays = !s.replays,
            Action::Recordings if s.provider != Selection::NeedsChoice => s.recordings = !s.recordings,
            Action::Replays | Action::Recordings => return,
            Action::Clipboard => s.copy_link = !s.copy_link,
            Action::PathStyle => s.path_style = !s.path_style,
            Action::Presign => s.presign = !s.presign,
            Action::Clear(f) => match f {
                Access => s.access = Default::default(),
                Secret => s.secret = Default::default(),
                _ => return,
            },
            Action::Test => {
                (self.on_event)(UiEvent::TestUpload(s.clone()));
                (self.wake)();
                self.sharing.show_settings = false;
                self.sharing.page = 0;
                self.scroll_to(0.0);
                return;
            }
            Action::Cancel(id) => {
                (self.on_event)(UiEvent::CancelUpload(id));
                (self.wake)();
                return;
            }
            Action::OpenUrl(url) => {
                if !open_url(self.hwnd, url) {
                    self.show_banner("Could not open the link", true);
                }
                return;
            }
            Action::Copy(id) | Action::Open(id) | Action::Play(id) => {
                let Some(row) = self.snapshot.uploads.iter().find(|r| r.id == id) else {
                    return;
                };
                let (message, ok) = match action {
                    Action::Play(_) => {
                        if row.local.as_deref().is_some_and(|p| open_local(self.hwnd, p)) {
                            return;
                        }
                        ("Local preview unavailable. Open the share link instead.", false)
                    }
                    Action::Open(_) => {
                        let Some(link) = row.link.as_deref() else { return };
                        if open_url(self.hwnd, link) {
                            return;
                        }
                        ("Could not open the share link", false)
                    }
                    _ => {
                        let Some(link) = row.link.as_deref() else { return };
                        if uploads::copy_link(self.hwnd.0 as isize, link) {
                            ("Link copied", true)
                        } else {
                            ("Clipboard busy. Try again.", false)
                        }
                    }
                };
                self.show_banner(message, !ok);
                return;
            }
        }
        self.emit_apply_now()
    }
}

fn act(a: Action) -> UiAction {
    UiAction::Upload(a)
}

fn draw_link(
    r: &Renderer,
    p: &Palette,
    text: &str,
    kind: TextKind,
    x: f32,
    y: f32,
    max_w: f32,
    row_h: f32,
    action: Action,
    hovered_id: Option<u64>,
    hits: &mut Vec<HitBox>,
    next: &mut u64,
) {
    let (tw, th) = r.measure_text(text, kind, max_w);
    let draw_w = tw.min(max_w).max(16.0);
    let id = alloc_id(next);
    let hovered = hovered_id == Some(id);
    let color = if hovered { p.accent_hover } else { p.accent_text };
    let bounds = rect(x, y, max_w, row_h);
    r.draw_text(text, kind, bounds, color, true);
    let text_bottom = y + ((row_h + th) * 0.5).min(row_h - 1.0);
    let ul_y = r.snap(text_bottom) - 0.5;
    let ul_color = if hovered { p.accent_hover } else { with_alpha(p.accent_text, 0.45) };
    r.draw_line(x, ul_y, x + draw_w, ul_y, ul_color, 1.0);
    hits.push(HitBox {
        id,
        rect: rect(x, y, draw_w, row_h),
        action: act(action),
        cursor: CursorKind::Hand,
        enabled: true,
    });
}

fn draw_play_icon(r: &Renderer, cx: f32, cy: f32, radius: f32, color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F) {
    let s = radius * 0.62;
    let x0 = cx - s * 0.45;
    let x1 = cx + s * 0.72;
    let y0 = cy - s * 0.78;
    let y1 = cy + s * 0.78;
    r.draw_line(x0, y0, x1, cy, color, 1.6);
    r.draw_line(x1, cy, x0, y1, color, 1.6);
    r.draw_line(x0, y1, x0, y0, color, 1.6);
}

fn draw_thumb(
    r: &Renderer,
    p: &Palette,
    panel: &Panel,
    bounds: D2D_RECT_F,
    path: Option<&Path>,
    playable: bool,
    row_id: u64,
    hovered_id: Option<u64>,
    hits: &mut Vec<HitBox>,
    next: &mut u64,
) {
    let hit_id = playable.then(|| alloc_id(next));
    let hovered = hit_id.is_some() && hovered_id == hit_id;

    let bmp = path.and_then(|local| {
        if !r.has_thumb(local) {
            panel.request_thumb(local);
            None
        } else {
            r.get_thumb(local)
        }
    });

    if let Some(bmp) = bmp {
        r.fill_round(bounds, THUMB_RADIUS_DIP, p.control_active);
        r.draw_bitmap(bmp, bounds);
    } else {
        r.fill_round(bounds, THUMB_RADIUS_DIP, p.control_bg);
        let cx = (bounds.left + bounds.right) * 0.5;
        let cy = (bounds.top + bounds.bottom) * 0.5;
        r.fill_circle(cx, cy, 15.0, with_alpha(p.control_hover, 0.85));
        draw_play_icon(r, cx, cy, 12.0, p.text_secondary);
    }

    if hovered && bmp.is_some() {
        let cx = (bounds.left + bounds.right) * 0.5;
        let cy = (bounds.top + bounds.bottom) * 0.5;
        r.fill_round(bounds, THUMB_RADIUS_DIP, rgba(0, 0, 0, 0.28));
        r.fill_circle(cx, cy, 16.0, rgba(0, 0, 0, 0.62));
        draw_play_icon(r, cx, cy, 12.0, rgb(0xFF, 0xFF, 0xFF));
    }

    r.stroke_round(
        bounds,
        THUMB_RADIUS_DIP,
        if hovered { p.accent } else { p.card_border },
        if hovered { 1.3 } else { 1.0 },
    );

    if let Some(id) = hit_id {
        hits.push(HitBox {
            id,
            rect: bounds,
            action: act(Action::Play(row_id)),
            cursor: CursorKind::Hand,
            enabled: true,
        });
    }
}

pub(super) fn draw(
    r: &Renderer,
    p: &Palette,
    v: &PageView<'_>,
    origin: D2D_RECT_F,
    hits: &mut Vec<HitBox>,
    next: &mut u64,
    focus: &mut Option<(TextKey, D2D_RECT_F, f32)>,
) -> f32 {
    let (x, w, mut y) = (origin.left, origin.right - origin.left, origin.top);
    let panel = v.sharing;
    let s = &v.config.uploads;
    let active = v.uploads.iter().find(|row| row.active);
    let uploads_label = if let Some(row) = active {
        format!("Uploads · {} {}%", row.status, row.percent.unwrap_or(0))
    } else {
        "Uploads".into()
    };
    draw_pill_row(
        r,
        p,
        rect(x, y, w, 36.0),
        &[
            (&uploads_label, !panel.show_settings, true, act(Action::ShowSettings(false))),
            ("Upload settings", panel.show_settings, true, act(Action::ShowSettings(true))),
        ],
        true,
        v.hovered_id,
        hits,
        next,
    );
    y += 46.0;
    let button = |bounds: D2D_RECT_F, label: &str, action: Action, hits: &mut Vec<HitBox>, next: &mut u64| {
        let id = alloc_id(next);
        draw_button(
            r,
            p,
            bounds,
            label,
            ButtonStyle::Secondary,
            v.hovered_id == Some(id),
            true,
            None,
        );
        hits.push(HitBox {
            id,
            rect: bounds,
            action: act(action),
            cursor: CursorKind::Hand,
            enabled: true,
        });
    };
    if !panel.show_settings {
        let pages = v.uploads.len().div_ceil(6).max(1);
        let page = panel.page.min(pages - 1);
        if v.uploads.is_empty() {
            let card = rect(x, y, w, 88.0);
            draw_card_frame(r, p, card, false, false);
            draw_setting_card_text(
                r,
                p,
                card,
                "No uploads yet",
                "Enable replay or recording uploads to see progress and links here.",
                0.0,
                true,
            );
            y += 88.0
        } else {
            if pages > 1 {
                r.draw_text(
                    &format!("Page {} of {pages}", page + 1),
                    TextKind::Small,
                    rect(x + 4.0, y, w - 180.0, 30.0),
                    p.text_secondary,
                    true,
                );
                if page > 0 {
                    button(
                        rect(x + w - 168.0, y, 80.0, 30.0),
                        "Newer",
                        Action::Page(page - 1),
                        hits,
                        next,
                    )
                }
                if page + 1 < pages {
                    button(
                        rect(x + w - 80.0, y, 80.0, 30.0),
                        "Older",
                        Action::Page(page + 1),
                        hits,
                        next,
                    )
                }
                y += 40.0;
            }
            let (thumb_w, thumb_h) = if w < 470.0 { (120.0, 68.0) } else { (136.0, 76.0) };
            let card_pad = 12.0;
            let thumb_gap = 14.0;
            for row in v.uploads.iter().skip(page * 6).take(6) {
                if let Some(link) = &row.link {
                    let card_h = thumb_h + card_pad * 2.0;
                    let card = rect(x, y, w, card_h);
                    draw_card_frame(r, p, card, false, false);

                    let thumb_r = rect(x + card_pad, y + card_pad, thumb_w, thumb_h);
                    draw_thumb(
                        r,
                        p,
                        panel,
                        thumb_r,
                        row.local.as_deref(),
                        row.local.is_some(),
                        row.id,
                        v.hovered_id,
                        hits,
                        next,
                    );

                    let tx = thumb_r.right + thumb_gap;
                    let tw = (card.right - card_pad - tx).max(120.0);
                    r.draw_text(&row.name, TextKind::Label, rect(tx, y + card_pad, tw, 20.0), p.text_primary, true);

                    let clean_link = link.split('?').next().unwrap_or(link);
                    draw_link(
                        r,
                        p,
                        clean_link,
                        TextKind::Small,
                        tx,
                        y + card_pad + 22.0,
                        tw,
                        20.0,
                        Action::Open(row.id),
                        v.hovered_id,
                        hits,
                        next,
                    );

                    let by = card.bottom - card_pad - 30.0;
                    let (copy_lbl, open_lbl, play_lbl, bw_copy, bw_open, bw_play, bgap) = if tw >= 292.0 {
                        ("Copy link", "Open link", "Play local", 90.0, 90.0, 96.0, 8.0)
                    } else {
                        ("Copy", "Open", "Play", 66.0, 66.0, 66.0, 6.0)
                    };
                    button(rect(tx, by, bw_copy, 30.0), copy_lbl, Action::Copy(row.id), hits, next);
                    button(rect(tx + bw_copy + bgap, by, bw_open, 30.0), open_lbl, Action::Open(row.id), hits, next);
                    button(
                        rect(tx + bw_copy + bw_open + bgap * 2.0, by, bw_play, 30.0),
                        play_lbl,
                        Action::Play(row.id),
                        hits,
                        next,
                    );
                    y += card_h + 10.0;
                } else if row.active {
                    let status = if let Some(n) = row.percent {
                        format!("{} · {n}%", row.status)
                    } else {
                        row.status.clone()
                    };
                    let has_thumb = row.local.is_some();
                    let card_h = if has_thumb { thumb_h + card_pad * 2.0 } else { 72.0 };
                    let card = rect(x, y, w, card_h);
                    draw_card_frame(r, p, card, false, false);

                    let tx = if has_thumb {
                        let thumb_r = rect(x + card_pad, y + card_pad, thumb_w, thumb_h);
                        draw_thumb(r, p, panel, thumb_r, row.local.as_deref(), false, row.id, v.hovered_id, hits, next);
                        thumb_r.right + thumb_gap
                    } else {
                        x + 16.0
                    };
                    let right_pad = if has_thumb { card_pad } else { 16.0 };
                    let tw = (card.right - right_pad - 90.0 - tx).max(100.0);
                    let bar_w = (card.right - right_pad - tx).max(100.0);
                    let top_y = y + card_pad;
                    r.draw_text(&row.name, TextKind::Label, rect(tx, top_y, tw, 22.0), p.text_primary, true);
                    r.draw_text(&status, TextKind::Desc, rect(tx, top_y + 23.0, tw, 20.0), p.text_secondary, true);
                    button(
                        rect(card.right - right_pad - 78.0, top_y + 2.0, 78.0, 30.0),
                        "Cancel",
                        Action::Cancel(row.id),
                        hits,
                        next,
                    );
                    let bar_y = card.bottom - card_pad - 6.0;
                    r.fill_round(rect(tx, bar_y, bar_w, 4.0), 2.0, p.control_bg);
                    if let Some(n) = row.percent {
                        r.fill_round(
                            rect(tx, bar_y, bar_w * n as f32 / 100.0, 4.0),
                            2.0,
                            p.accent,
                        )
                    }
                    y += card_h + 10.0;
                } else {
                    let h = measure_setting_card_height(r, w, &row.name, &row.status, 0.0);
                    let card = rect(x, y, w, h);
                    draw_card_frame(r, p, card, false, false);
                    draw_setting_card_text(r, p, card, &row.name, &row.status, 0.0, true);
                    if row.failed {
                        r.fill_round(rect(x + 2.0, y + 14.0, 3.0, h - 28.0), 1.5, p.danger);
                    }
                    y += h + 10.0;
                }
            }
        }
        return y - origin.top;
    }

    let info = match s.provider {
        Selection::NeedsChoice => {
            "Your previous upload provider is no longer available. Choose Auto or Custom, then enable uploads again."
        }
        Selection::Auto => "No account needed. Anyone with the link can view your clip.",
        Selection::Custom => {
            "S3-compatible storage or Cloudflare R2. Use HTTPS and your own keys. Public links follow your bucket’s retention policy."
        }
    };
    let h = measure_setting_card_height(r, w, "Upload Provider", info, 0.0) + 48.0;
    let bounds = rect(x, y, w, h);
    draw_card_frame(r, p, bounds, false, false);
    draw_setting_card_text(r, p, bounds, "Upload Provider", info, 0.0, true);
    let options = [("Auto", Selection::Auto), ("Custom", Selection::Custom)];
    draw_pill_row(
        r,
        p,
        rect(x + 16.0, y + h - 48.0, w - 32.0, 34.0),
        &options.map(|(name, value)| (name, value == s.provider, true, act(Action::Choose(value)))),
        true,
        v.hovered_id,
        hits,
        next,
    );
    y += h + 10.0;

    let fields: &[Field] = match s.provider {
        Selection::Auto | Selection::NeedsChoice => &[],
        Selection::Custom => &[Endpoint, Bucket, Region, Access, Secret, Prefix, Delivery],
    };
    for &field in fields {
        if field == Delivery && s.presign {
            continue;
        }
        let (label, hint) = field.label();
        let stored = field.stored(s);
        let b = rect(x, y, w, 52.0);
        draw_card_frame(r, p, b, false, false);
        let (_, lh) = r.measure_text(label, TextKind::Label, 148.0);
        r.draw_text(
            label,
            TextKind::Label,
            rect(x + 16.0, y + (52.0 - lh) * 0.5, 148.0, lh),
            p.text_primary,
            false,
        );
        let input = rect(x + 166.0, y + 10.0, w - 182.0 - if stored { 70.0 } else { 0.0 }, 32.0);
        let id = alloc_id(next);
        let key = TextKey::Upload(field);
        let focused = v.focused_text == Some(key);
        let mut state = panel.fields[field as usize].clone();
        if field.private() {
            state.cursor = state.text[..state.cursor].chars().count();
            state.text = "*".repeat(state.text.chars().count());
        }
        draw_text_box(
            r,
            p,
            input,
            &state,
            if stored { "Saved · type to replace" } else { hint },
            focused,
            v.hovered_id == Some(id),
            true,
            v.caret_visible,
            None,
        );
        if focused {
            *focus = Some((key, input, 10.0))
        }
        hits.push(HitBox {
            id,
            rect: input,
            action: UiAction::FocusText(key),
            cursor: CursorKind::IBeam,
            enabled: true,
        });
        if stored {
            button(
                rect(x + w - 78.0, y + 11.0, 62.0, 30.0),
                "Clear",
                Action::Clear(field),
                hits,
                next,
            )
        }
        y += 60.0;
    }

    let toggles = [
        (
            "Path-style URLs",
            "Place the bucket in the path. Recommended for R2.",
            s.path_style,
            Action::PathStyle,
        ),
        (
            "Signed download links",
            "Allow anyone with the signed link to read this file for 24 hours. Required for private buckets.",
            s.presign,
            Action::Presign,
        ),
        (
            "Upload saved replays",
            "Share each new replay after it finishes saving.",
            s.replays,
            Action::Replays,
        ),
        (
            "Upload completed recordings",
            "Share each new recording when you stop recording.",
            s.recordings,
            Action::Recordings,
        ),
        (
            "Copy link on success",
            "Replace the clipboard with the confirmed share link.",
            s.copy_link,
            Action::Clipboard,
        ),
    ];
    for (i, (label, desc, on, a)) in toggles.into_iter().enumerate() {
        if i < 2 && s.provider != Selection::Custom {
            continue;
        }
        y += draw_toggle_card(
            r,
            p,
            x,
            y,
            w,
            label,
            desc,
            on,
            s.provider != Selection::NeedsChoice || i == 4,
            act(a),
            v.hovered_id,
            v.toggle_anim,
            hits,
            next,
        ) + 10.0;
        if i == 1 {
            button(rect(x, y, 150.0, 32.0), "Test Connection", Action::Test, hits, next);
            y += 42.0;
        }
    }

    if s.provider == Selection::Auto {
        let title = "Services";
        let title_h = r.measure_text(title, TextKind::Label, (w - 32.0).max(120.0)).1;
        let row_h = 21.0;
        let h = 12.0 + title_h + 6.0 + SERVICES.len() as f32 * row_h + 12.0;
        let card = rect(x, y, w, h);
        draw_card_frame(r, p, card, false, false);
        r.draw_text(
            title,
            TextKind::Label,
            rect(x + 16.0, y + 12.0, (w - 32.0).max(120.0), title_h + 4.0),
            p.text_primary,
            false,
        );
        let mut sy = y + 12.0 + title_h + 6.0;
        for (name, url) in SERVICES {
            draw_link(
                r,
                p,
                name,
                TextKind::Small,
                x + 16.0,
                sy,
                (w - 32.0).max(120.0),
                row_h,
                Action::OpenUrl(url),
                v.hovered_id,
                hits,
                next,
            );
            sy += row_h;
        }
        y += h;
    }
    y - origin.top
}

fn load_explorer_thumbnail(path: &Path, target_w: u32, target_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    unsafe {
        let hpath = HSTRING::from(path.as_os_str());
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&hpath, None).ok()?;
        let size = SIZE {
            cx: target_w as i32,
            cy: target_h as i32,
        };
        let (hbmp, cover) = match factory.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK) {
            Ok(bmp) => (bmp, true),
            Err(_) => (factory.GetImage(size, SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK).ok()?, false),
        };
        let result = hbitmap_to_bgra(hbmp, target_w, target_h, cover);
        let _ = DeleteObject(hbmp.into());
        result
    }
}

fn hbitmap_to_bgra(hbmp: HBITMAP, dst_w: u32, dst_h: u32, cover: bool) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    if unsafe { GetObjectW(hbmp.into(), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) } == 0 {
        return None;
    }
    let (src_w, src_h) = (bm.bmWidth, bm.bmHeight.abs());
    if src_w <= 0 || src_h <= 0 {
        return None;
    }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: src_w,
            biHeight: -src_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut src = vec![0u8; (src_w as usize) * (src_h as usize) * 4];
    let ok = unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            src_h as u32,
            Some(src.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        lines > 0
    };
    if !ok {
        return None;
    }
    let has_alpha = src.chunks_exact(4).any(|px| px[3] != 0);
    if !has_alpha {
        for px in src.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    let (sw, sh, dw, dh) = (src_w as f32, src_h as f32, dst_w as f32, dst_h as f32);
    let scale = if cover {
        (dw / sw).max(dh / sh)
    } else {
        (dw / sw).min(dh / sh)
    };
    let scaled_w = sw * scale;
    let scaled_h = sh * scale;
    let off_x = (dw - scaled_w) * 0.5;
    let off_y = (dh - scaled_h) * 0.5;
    let radius = THUMB_RADIUS_DIP * (dst_w as f32 / 136.0);

    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for dy in 0..dst_h {
        for dx in 0..dst_w {
            let sx = (dx as f32 + 0.5 - off_x) / scale - 0.5;
            let sy = (dy as f32 + 0.5 - off_y) / scale - 0.5;
            let idx = ((dy * dst_w + dx) * 4) as usize;
            if !cover && (sx < -0.5 || sy < -0.5 || sx > sw - 0.5 || sy > sh - 0.5) {
                continue;
            }
            let x0 = sx.floor().clamp(0.0, sw - 1.0) as usize;
            let y0 = sy.floor().clamp(0.0, sh - 1.0) as usize;
            let x1 = (x0 + 1).min(src_w as usize - 1);
            let y1 = (y0 + 1).min(src_h as usize - 1);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);
            let fy = (sy - y0 as f32).clamp(0.0, 1.0);

            let sample = |x: usize, y: usize| -> [f32; 4] {
                let i = (y * src_w as usize + x) * 4;
                [src[i] as f32, src[i + 1] as f32, src[i + 2] as f32, src[i + 3] as f32]
            };
            let p00 = sample(x0, y0);
            let p10 = sample(x1, y0);
            let p01 = sample(x0, y1);
            let p11 = sample(x1, y1);
            let mut c = [0.0f32; 4];
            for ch in 0..4 {
                let top = p00[ch] + (p10[ch] - p00[ch]) * fx;
                let bot = p01[ch] + (p11[ch] - p01[ch]) * fx;
                c[ch] = top + (bot - top) * fy;
            }

            let mask = if cover {
                rounded_coverage(dx as f32 + 0.5, dy as f32 + 0.5, dw, dh, radius)
            } else {
                1.0
            };
            let a = (c[3] / 255.0 * mask).clamp(0.0, 1.0);
            // If source already has alpha, assume premultiplied BGRA from Windows Shell and only apply mask.
            let rgb_scale = if has_alpha { mask } else { a };
            out[idx] = (c[0] * rgb_scale).round().clamp(0.0, 255.0) as u8;
            out[idx + 1] = (c[1] * rgb_scale).round().clamp(0.0, 255.0) as u8;
            out[idx + 2] = (c[2] * rgb_scale).round().clamp(0.0, 255.0) as u8;
            out[idx + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    Some((dst_w, dst_h, out))
}

fn rounded_coverage(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let cx = if x < r {
        r
    } else if x > w - r {
        w - r
    } else {
        return 1.0;
    };
    let cy = if y < r {
        r
    } else if y > h - r {
        h - r
    } else {
        return 1.0;
    };
    let dist = ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt();
    (r + 0.5 - dist).clamp(0.0, 1.0)
}
