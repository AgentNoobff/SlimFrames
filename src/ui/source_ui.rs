//! Multi-monitor layout calculation and source list helpers.

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use super::renderer::{Renderer, TextKind};
use super::theme::{Palette, with_alpha};
use super::widgets::{HitBox, TextKey, UiAction, contains, draw_text_box, rect};
use crate::config::SourceTarget;
use crate::platform::capture::{MonitorInfo, WindowInfo};

#[derive(Clone, Debug)]
pub struct MonitorTile {
    pub monitor: MonitorInfo,
    pub rect: D2D_RECT_F,
}

/// Maps physical monitor rectangles proportionally into `canvas` DIP bounds.
pub fn layout_monitor_tiles(monitors: &[MonitorInfo], canvas: D2D_RECT_F) -> Vec<MonitorTile> {
    if monitors.is_empty() {
        return Vec::new();
    }
    let min_x = monitors.iter().map(|m| m.rect[0]).min().unwrap_or(0) as f32;
    let min_y = monitors.iter().map(|m| m.rect[1]).min().unwrap_or(0) as f32;
    let max_x = monitors.iter().map(|m| m.rect[2]).max().unwrap_or(1920) as f32;
    let max_y = monitors.iter().map(|m| m.rect[3]).max().unwrap_or(1080) as f32;

    let total_w = (max_x - min_x).max(1.0);
    let total_h = (max_y - min_y).max(1.0);
    let pad = 12.0;
    let avail_w = (canvas.right - canvas.left - pad * 2.0).max(40.0);
    let avail_h = (canvas.bottom - canvas.top - pad * 2.0).max(40.0);
    let scale = (avail_w / total_w).min(avail_h / total_h);

    let drawn_w = total_w * scale;
    let drawn_h = total_h * scale;
    let origin_x = canvas.left + pad + (avail_w - drawn_w) * 0.5;
    let origin_y = canvas.top + pad + (avail_h - drawn_h) * 0.5;

    monitors
        .iter()
        .map(|m| {
            let gap = if monitors.len() > 1 { 2.5 } else { 0.0 };
            let l = origin_x + (m.rect[0] as f32 - min_x) * scale + gap;
            let t = origin_y + (m.rect[1] as f32 - min_y) * scale + gap;
            let r = origin_x + (m.rect[2] as f32 - min_x) * scale - gap;
            let b = origin_y + (m.rect[3] as f32 - min_y) * scale - gap;
            MonitorTile {
                monitor: m.clone(),
                rect: D2D_RECT_F {
                    left: l,
                    top: t,
                    right: r.max(l + 44.0),
                    bottom: b.max(t + 36.0),
                },
            }
        })
        .collect()
}

pub fn draw_monitor_diagram(
    r: &Renderer,
    p: &Palette,
    monitors: &[MonitorInfo],
    source: &SourceTarget,
    canvas: D2D_RECT_F,
    hovered_id: Option<u64>,
    enabled: bool,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) {
    r.fill_round(canvas, 8.0, p.card_bg);
    r.stroke_round(canvas, 8.0, p.card_border, 1.0);

    let tiles = layout_monitor_tiles(monitors, canvas);
    if tiles.is_empty() {
        r.draw_text("No displays detected", TextKind::Center, canvas, p.text_muted, true);
        return;
    }

    let selected_idx = match source {
        SourceTarget::PrimaryMonitor => 0,
        SourceTarget::Monitor { index } => *index,
        SourceTarget::Window { .. } => usize::MAX,
    };

    for tile in tiles {
        let id = *next_id;
        *next_id += 1;
        let is_sel = tile.monitor.index == selected_idx;
        let hovered = hovered_id == Some(id);

        let bg = if is_sel {
            p.accent_soft
        } else if hovered && enabled {
            p.control_hover
        } else {
            p.control_bg
        };
        let border = if is_sel { p.accent } else { p.control_border };
        r.fill_round(tile.rect, 6.0, bg);
        r.stroke_round(tile.rect, 6.0, border, if is_sel { 1.6 } else { 1.0 });

        let mw = (tile.monitor.rect[2] - tile.monitor.rect[0]).max(0);
        let mh = (tile.monitor.rect[3] - tile.monitor.rect[1]).max(0);
        let tile_w = tile.rect.right - tile.rect.left;
        let tile_h = tile.rect.bottom - tile.rect.top;

        let title = if tile.monitor.is_primary {
            format!("Display {} (Primary)", tile.monitor.index + 1)
        } else {
            format!("Display {}", tile.monitor.index + 1)
        };
        let specs = if tile.monitor.dpi != 96 {
            let pct = (tile.monitor.dpi as f32 / 96.0 * 100.0).round() as u32;
            format!("{mw}x{mh} · {} Hz · {pct}%", tile.monitor.refresh_hz)
        } else {
            format!("{mw}x{mh} · {} Hz", tile.monitor.refresh_hz)
        };

        let fg = if enabled { p.text_primary } else { p.text_muted };
        let sub_fg = if is_sel { p.accent } else { p.text_secondary };
        if tile_h >= 62.0 {
            let cy = (tile.rect.top + tile.rect.bottom) * 0.5;
            r.draw_text(
                &title,
                TextKind::CenterBold,
                rect(tile.rect.left + 6.0, cy - 22.0, tile_w - 12.0, 18.0),
                fg,
                true,
            );
            if tile_w >= 110.0 {
                r.draw_text(
                    &tile.monitor.friendly_name,
                    TextKind::Center,
                    rect(tile.rect.left + 6.0, cy - 5.0, tile_w - 12.0, 16.0),
                    p.text_secondary,
                    true,
                );
            }
            r.draw_text(
                &specs,
                TextKind::Center,
                rect(tile.rect.left + 6.0, cy + 12.0, tile_w - 12.0, 16.0),
                sub_fg,
                true,
            );
        } else {
            r.draw_text(&title, TextKind::CenterBold, tile.rect, fg, true);
        }

        hits.push(HitBox {
            id,
            rect: tile.rect,
            action: UiAction::SelectMonitor {
                index: tile.monitor.index,
                is_primary: tile.monitor.is_primary,
            },
            cursor: super::widgets::CursorKind::Hand,
            enabled,
        });
    }
}

pub fn draw_window_picker(
    r: &mut Renderer,
    p: &Palette,
    windows: &[WindowInfo],
    filter_text: &super::widgets::TextBoxState,
    title_match_text: &super::widgets::TextBoxState,
    focused: Option<TextKey>,
    caret_visible: bool,
    current_needle: &str,
    bounds: D2D_RECT_F,
    hovered_id: Option<u64>,
    enabled: bool,
    hits: &mut Vec<HitBox>,
    next_id: &mut u64,
) -> f32 {
    let w = bounds.right - bounds.left;
    let mut y = bounds.top;

    // Filter bar and action buttons
    let btn_pick_w = 128.0;
    let btn_ref_w = 74.0;
    let filter_w = (w - btn_pick_w - btn_ref_w - 16.0).max(120.0);
    let filter_rect = rect(bounds.left, y, filter_w, 32.0);
    let id_filter = *next_id;
    *next_id += 1;
    draw_text_box(
        r,
        p,
        filter_rect,
        filter_text,
        "Filter open windows...",
        focused == Some(TextKey::WindowFilter),
        hovered_id == Some(id_filter),
        enabled,
        caret_visible,
        Some(super::theme::IconKind::Search),
    );
    hits.push(HitBox {
        id: id_filter,
        rect: filter_rect,
        action: UiAction::FocusText(TextKey::WindowFilter),
        cursor: super::widgets::CursorKind::IBeam,
        enabled,
    });

    let pick_rect = rect(filter_rect.right + 8.0, y, btn_pick_w, 32.0);
    let id_pick = *next_id;
    *next_id += 1;
    super::widgets::draw_button(
        r,
        p,
        pick_rect,
        "Pick on Screen",
        super::widgets::ButtonStyle::Primary,
        hovered_id == Some(id_pick),
        enabled,
        Some(super::theme::IconKind::Crosshair),
    );
    hits.push(HitBox {
        id: id_pick,
        rect: pick_rect,
        action: UiAction::PickWindowOnScreen,
        cursor: super::widgets::CursorKind::Hand,
        enabled,
    });

    let ref_rect = rect(pick_rect.right + 8.0, y, btn_ref_w, 32.0);
    let id_ref = *next_id;
    *next_id += 1;
    super::widgets::draw_button(
        r,
        p,
        ref_rect,
        "Refresh",
        super::widgets::ButtonStyle::Secondary,
        hovered_id == Some(id_ref),
        enabled,
        None,
    );
    hits.push(HitBox {
        id: id_ref,
        rect: ref_rect,
        action: UiAction::RefreshSources,
        cursor: super::widgets::CursorKind::Hand,
        enabled,
    });

    y += 40.0;

    // Open windows list container
    let q = filter_text.text.trim().to_ascii_lowercase();
    let filtered: Vec<&WindowInfo> = windows
        .iter()
        .filter(|win| {
            q.is_empty()
                || win.title.to_ascii_lowercase().contains(&q)
                || win.exe.to_ascii_lowercase().contains(&q)
        })
        .collect();

    let visible_rows = filtered.len().clamp(1, 5);
    let row_h = 38.0;
    let list_h = visible_rows as f32 * row_h + 8.0;
    let list_rect = rect(bounds.left, y, w, list_h);
    r.fill_round(list_rect, 8.0, p.card_bg);
    r.stroke_round(list_rect, 8.0, p.card_border, 1.0);

    if filtered.is_empty() {
        r.draw_text("No matching open windows", TextKind::Center, list_rect, p.text_muted, true);
    } else {
        let needle_low = current_needle.trim().to_ascii_lowercase();
        let mut ry = list_rect.top + 4.0;
        for win in filtered.into_iter().take(5) {
            let row_rect = rect(list_rect.left + 4.0, ry, w - 8.0, row_h);
            let id = *next_id;
            *next_id += 1;
            let matched = !needle_low.is_empty() && win.title.to_ascii_lowercase().contains(&needle_low);
            let hovered = hovered_id == Some(id);
            if matched {
                r.fill_round(row_rect, 6.0, p.accent_soft);
            } else if hovered && enabled {
                r.fill_round(row_rect, 6.0, with_alpha(p.control_hover, 0.7));
            }

            // Icon
            let icon_rect = rect(row_rect.left + 10.0, row_rect.top + 9.0, 20.0, 20.0);
            if let Some(bmp) = r.cache_icon(win.hwnd, win.icon_bgra.as_ref()).cloned() {
                r.draw_bitmap(&bmp, icon_rect);
            } else {
                r.fill_round(icon_rect, 4.0, p.control_bg);
            }

            let ww = (win.rect[2] - win.rect[0]).max(0);
            let wh = (win.rect[3] - win.rect[1]).max(0);
            let meta = if win.is_minimized {
                format!("{}  Minimized", win.exe)
            } else if ww > 0 && wh > 0 {
                format!("{}  {ww}x{wh}", win.exe)
            } else {
                win.exe.clone()
            };
            let meta_w = 160.0;
            let title_w = (row_rect.right - row_rect.left - 44.0 - meta_w).max(60.0);
            let fg = if !enabled { p.text_muted } else if matched { p.accent } else { p.text_primary };
            r.draw_text(&win.title, TextKind::Small, rect(row_rect.left + 38.0, row_rect.top, title_w, row_h), fg, true);
            r.draw_text(&meta, TextKind::SmallRight, rect(row_rect.right - meta_w - 10.0, row_rect.top, meta_w, row_h), p.text_muted, true);

            hits.push(HitBox {
                id,
                rect: row_rect,
                action: UiAction::SelectWindow { title: win.title.clone() },
                cursor: super::widgets::CursorKind::Hand,
                enabled,
            });
            ry += row_h;
        }
    }

    y += list_h + 10.0;

    // Editable title match field
    let match_card = rect(bounds.left, y, w, 58.0);
    r.fill_round(match_card, 8.0, p.card_bg);
    r.stroke_round(match_card, 8.0, p.card_border, 1.0);
    let label_w = (w - 270.0).max(120.0);
    r.draw_text("Window Title Match", TextKind::Label, rect(match_card.left + 16.0, match_card.top + 10.0, label_w, 20.0), p.text_primary, true);
    r.draw_text(
        "Matches any window containing this text",
        TextKind::Desc,
        rect(match_card.left + 16.0, match_card.top + 31.0, label_w, 18.0),
        p.text_secondary,
        true,
    );
    let input_rect = rect(match_card.right - 242.0, match_card.top + 13.0, 226.0, 32.0);
    let id_match = *next_id;
    *next_id += 1;
    draw_text_box(
        r,
        p,
        input_rect,
        title_match_text,
        "e.g. Minecraft",
        focused == Some(TextKey::WindowTitleMatch),
        hovered_id == Some(id_match),
        enabled,
        caret_visible,
        None,
    );
    hits.push(HitBox {
        id: id_match,
        rect: input_rect,
        action: UiAction::FocusText(TextKey::WindowTitleMatch),
        cursor: super::widgets::CursorKind::IBeam,
        enabled,
    });

    let _ = contains;
    y + 58.0 - bounds.top
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(index: usize, primary: bool, rect: [i32; 4]) -> MonitorInfo {
        MonitorInfo {
            index,
            is_primary: primary,
            hmonitor: (index + 1) as isize,
            rect,
            dpi: 96,
            refresh_hz: 60,
            friendly_name: "Test".to_owned(),
        }
    }

    #[test]
    fn monitor_tiles_handle_negative_virtual_coordinates_proportionally() {
        let monitors = vec![
            mon(0, true, [0, 0, 1920, 1080]),
            mon(1, false, [-1280, 180, 0, 900]),
        ];
        let tiles = layout_monitor_tiles(&monitors, rect(0.0, 0.0, 400.0, 140.0));
        assert_eq!(tiles.len(), 2);
        // Secondary display on the left should sit to the left of primary display
        assert!(tiles[1].rect.right <= tiles[0].rect.left + 1.0);
        assert!(tiles[1].rect.left >= 12.0);
        assert!(tiles[0].rect.right <= 388.0);
    }
}
