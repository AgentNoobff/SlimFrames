//! Topmost capture-excluded overlays for interactive screen region cropping and window picking.

use std::ffi::c_void;

use super::theme::{Palette, colorref};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FillRect, GdiFlush, GetDC, GetStockObject,
    HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, NULL_BRUSH, OUT_DEFAULT_PRECIS, PS_SOLID,
    ReleaseDC, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GWLP_USERDATA,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_SIZEALL,
    IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, LoadCursorW, MSG, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW,
    SetCursor, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WM_SETCURSOR, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::config::Region;

/// Clamps and even-aligns an overlay-local drag rectangle into a source-relative `Region`.
pub fn clamp_region_in_target(
    sel_overlay_px: [i32; 4],
    overlay_origin: (i32, i32),
    target_bounds: [i32; 4],
) -> Option<Region> {
    let abs_l = overlay_origin.0 + sel_overlay_px[0].min(sel_overlay_px[2]);
    let abs_t = overlay_origin.1 + sel_overlay_px[1].min(sel_overlay_px[3]);
    let abs_r = overlay_origin.0 + sel_overlay_px[0].max(sel_overlay_px[2]);
    let abs_b = overlay_origin.1 + sel_overlay_px[1].max(sel_overlay_px[3]);

    let l = abs_l.clamp(target_bounds[0], target_bounds[2]);
    let t = abs_t.clamp(target_bounds[1], target_bounds[3]);
    let r = abs_r.clamp(target_bounds[0], target_bounds[2]);
    let b = abs_b.clamp(target_bounds[1], target_bounds[3]);

    let x = (l - target_bounds[0]).max(0) as u32;
    let y = (t - target_bounds[1]).max(0) as u32;
    let w = (r - l).max(0) as u32;
    let h = (b - t).max(0) as u32;
    let tw = (target_bounds[2] - target_bounds[0]).max(0) as u32;
    let th = (target_bounds[3] - target_bounds[1]).max(0) as u32;

    Region { x, y, width: w, height: h }.fit((tw, th))
}

struct SnapshotDib {
    bright_bmp: HBITMAP,
    dim_bmp: HBITMAP,
    back_bmp: HBITMAP,
    width: i32,
    height: i32,
}

impl SnapshotDib {
    fn capture(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        let width = width.max(1);
        let height = height.max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut p_bright: *mut c_void = std::ptr::null_mut();
            let mut p_dim: *mut c_void = std::ptr::null_mut();
            let mut p_back: *mut c_void = std::ptr::null_mut();

            let bright_bmp = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut p_bright, None, 0).ok()?;
            let dim_bmp = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut p_dim, None, 0).ok();
            let back_bmp = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut p_back, None, 0).ok();

            let (Some(dim_bmp), Some(back_bmp)) = (dim_bmp, back_bmp) else {
                let _ = DeleteObject(bright_bmp.into());
                if let Some(d) = dim_bmp {
                    let _ = DeleteObject(d.into());
                }
                let _ = DeleteDC(mem);
                let _ = ReleaseDC(None, screen);
                return None;
            };

            let old = SelectObject(mem, HGDIOBJ(bright_bmp.0));
            let _ = BitBlt(mem, 0, 0, width, height, Some(screen), x, y, SRCCOPY | CAPTUREBLT);
            SelectObject(mem, old);
            let _ = GdiFlush();
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);

            let bytes = (width as usize) * (height as usize) * 4;
            let src = std::slice::from_raw_parts(p_bright.cast::<u8>(), bytes);
            let dst = std::slice::from_raw_parts_mut(p_dim.cast::<u8>(), bytes);
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = ((s[0] as u16 * 105) >> 8) as u8;
                d[1] = ((s[1] as u16 * 105) >> 8) as u8;
                d[2] = ((s[2] as u16 * 105) >> 8) as u8;
                d[3] = 255;
            }

            Some(Self { bright_bmp, dim_bmp, back_bmp, width, height })
        }
    }
}

impl Drop for SnapshotDib {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bright_bmp.into());
            let _ = DeleteObject(self.dim_bmp.into());
            let _ = DeleteObject(self.back_bmp.into());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragHandle {
    None,
    New,
    Move,
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

struct RegionOverlayState {
    snap: SnapshotDib,
    overlay_origin: (i32, i32),
    target_bounds: [i32; 4],
    dpi: u32,
    font: HFONT,
    sel: Option<[i32; 4]>,
    drag: DragHandle,
    drag_anchor: (i32, i32),
    drag_start_sel: [i32; 4],
    confirmed: Option<Region>,
    done: bool,
    apply_btn: RECT,
    cancel_btn: RECT,
}

impl RegionOverlayState {
    fn px(&self, dips: i32) -> i32 {
        (dips * self.dpi as i32 / 96).max(1)
    }

    fn target_local_rect(&self) -> RECT {
        RECT {
            left: self.target_bounds[0] - self.overlay_origin.0,
            top: self.target_bounds[1] - self.overlay_origin.1,
            right: self.target_bounds[2] - self.overlay_origin.0,
            bottom: self.target_bounds[3] - self.overlay_origin.1,
        }
    }

    fn hit_handle(&self, x: i32, y: i32) -> DragHandle {
        let Some(s) = self.sel else { return DragHandle::New };
        let l = s[0].min(s[2]);
        let t = s[1].min(s[3]);
        let r = s[0].max(s[2]);
        let b = s[1].max(s[3]);
        let mx = (l + r) / 2;
        let my = (t + b) / 2;
        let tol = self.px(8);

        let near = |px: i32, py: i32| (x - px).abs() <= tol && (y - py).abs() <= tol;
        if near(l, t) { return DragHandle::NW; }
        if near(r, t) { return DragHandle::NE; }
        if near(r, b) { return DragHandle::SE; }
        if near(l, b) { return DragHandle::SW; }
        if near(mx, t) { return DragHandle::N; }
        if near(r, my) { return DragHandle::E; }
        if near(mx, b) { return DragHandle::S; }
        if near(l, my) { return DragHandle::W; }
        if x >= l && x <= r && y >= t && y <= b { return DragHandle::Move; }
        DragHandle::New
    }

    fn commit(&mut self, hwnd: HWND) {
        if let Some(s) = self.sel
            && let Some(reg) = clamp_region_in_target(s, self.overlay_origin, self.target_bounds)
        {
            self.confirmed = Some(reg);
            self.done = true;
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }
}

/// Launches a capture-excluded fullscreen region selector and returns the chosen crop.
pub fn select_region_visually(
    overlay_bounds: [i32; 4],
    target_bounds: [i32; 4],
    dpi: u32,
    initial: Option<Region>,
) -> Option<Region> {
    let ov_x = overlay_bounds[0];
    let ov_y = overlay_bounds[1];
    let ov_w = (overlay_bounds[2] - overlay_bounds[0]).max(1);
    let ov_h = (overlay_bounds[3] - overlay_bounds[1]).max(1);
    let snap = SnapshotDib::capture(ov_x, ov_y, ov_w, ov_h)?;

    let init_sel = initial.map(|r| {
        let l = (target_bounds[0] - ov_x) + r.x as i32;
        let t = (target_bounds[1] - ov_y) + r.y as i32;
        [l, t, l + r.width as i32, t + r.height as i32]
    });

    let font_h = -((13 * dpi as i32 / 96).max(11));
    let font = unsafe {
        CreateFontW(
            font_h, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        )
    };

    let mut state = Box::new(RegionOverlayState {
        snap,
        overlay_origin: (ov_x, ov_y),
        target_bounds,
        dpi: dpi.max(96),
        font,
        sel: init_sel,
        drag: DragHandle::None,
        drag_anchor: (0, 0),
        drag_start_sel: [0; 4],
        confirmed: None,
        done: false,
        apply_btn: RECT::default(),
        cancel_btn: RECT::default(),
    });

    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = w!("SlimFramesRegionOverlay");
    let wc = WNDCLASSW {
        style: windows::Win32::UI::WindowsAndMessaging::CS_DBLCLKS,
        lpfnWndProc: Some(region_wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            PCWSTR::null(),
            WS_POPUP,
            ov_x,
            ov_y,
            ov_w,
            ov_h,
            None,
            None,
            Some(instance.into()),
            Some((&raw mut *state).cast()),
        )
    }
    .ok()?;

    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    let mut msg = MSG::default();
    while !state.done && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let _ = unsafe { DeleteObject(state.font.into()) };
    state.confirmed
}

unsafe extern "system" fn region_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = unsafe { &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
        return LRESULT(0);
    }

    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut RegionOverlayState;
    let Some(st) = (unsafe { state_ptr.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
            let lx = pt.x - st.overlay_origin.0;
            let ly = pt.y - st.overlay_origin.1;
            let cursor_id = if point_in(st.apply_btn, lx, ly) || point_in(st.cancel_btn, lx, ly) {
                IDC_HAND
            } else {
                match st.hit_handle(lx, ly) {
                    DragHandle::NW | DragHandle::SE => IDC_SIZENWSE,
                    DragHandle::NE | DragHandle::SW => IDC_SIZENESW,
                    DragHandle::N | DragHandle::S => IDC_SIZENS,
                    DragHandle::E | DragHandle::W => IDC_SIZEWE,
                    DragHandle::Move => IDC_SIZEALL,
                    DragHandle::New | DragHandle::None => IDC_CROSS,
                }
            };
            if let Ok(cur) = unsafe { LoadCursorW(None, cursor_id) } {
                unsafe { SetCursor(Some(cur)) };
            }
            LRESULT(1)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            if vk == 0x1B {
                st.done = true;
                let _ = unsafe { DestroyWindow(hwnd) };
            } else if vk == 0x0D {
                st.commit(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            st.done = true;
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(s) = st.sel {
                let l = s[0].min(s[2]);
                let t = s[1].min(s[3]);
                let r = s[0].max(s[2]);
                let b = s[1].max(s[3]);
                if x >= l && x <= r && y >= t && y <= b {
                    st.commit(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if point_in(st.apply_btn, x, y) {
                st.commit(hwnd);
                return LRESULT(0);
            }
            if point_in(st.cancel_btn, x, y) {
                st.done = true;
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            let handle = st.hit_handle(x, y);
            st.drag = handle;
            st.drag_anchor = (x, y);
            if handle == DragHandle::New {
                let tgt = st.target_local_rect();
                let cx = x.clamp(tgt.left, tgt.right);
                let cy = y.clamp(tgt.top, tgt.bottom);
                st.sel = Some([cx, cy, cx, cy]);
                st.drag_start_sel = [cx, cy, cx, cy];
            } else if let Some(s) = st.sel {
                let norm = [s[0].min(s[2]), s[1].min(s[3]), s[0].max(s[2]), s[1].max(s[3])];
                st.sel = Some(norm);
                st.drag_start_sel = norm;
            }
            unsafe { SetCapture(hwnd) };
            let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if st.drag == DragHandle::None {
                return LRESULT(0);
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let tgt = st.target_local_rect();
            let cx = x.clamp(tgt.left, tgt.right);
            let cy = y.clamp(tgt.top, tgt.bottom);
            let dx = x - st.drag_anchor.0;
            let dy = y - st.drag_anchor.1;
            let mut s = st.drag_start_sel;

            match st.drag {
                DragHandle::New => {
                    s = [st.drag_start_sel[0], st.drag_start_sel[1], cx, cy];
                }
                DragHandle::Move => {
                    let w = s[2] - s[0];
                    let h = s[3] - s[1];
                    let nl = (s[0] + dx).clamp(tgt.left, (tgt.right - w).max(tgt.left));
                    let nt = (s[1] + dy).clamp(tgt.top, (tgt.bottom - h).max(tgt.top));
                    s = [nl, nt, nl + w, nt + h];
                }
                DragHandle::NW => { s[0] = cx; s[1] = cy; }
                DragHandle::N => { s[1] = cy; }
                DragHandle::NE => { s[2] = cx; s[1] = cy; }
                DragHandle::E => { s[2] = cx; }
                DragHandle::SE => { s[2] = cx; s[3] = cy; }
                DragHandle::S => { s[3] = cy; }
                DragHandle::SW => { s[0] = cx; s[3] = cy; }
                DragHandle::W => { s[0] = cx; }
                DragHandle::None => {}
            }
            st.sel = Some(s);
            let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.drag != DragHandle::None {
                let _ = unsafe { ReleaseCapture() };
                st.drag = DragHandle::None;
                if let Some(s) = st.sel {
                    if let Some(reg) = clamp_region_in_target(s, st.overlay_origin, st.target_bounds) {
                        let l = (st.target_bounds[0] - st.overlay_origin.0) + reg.x as i32;
                        let t = (st.target_bounds[1] - st.overlay_origin.1) + reg.y as i32;
                        st.sel = Some([l, t, l + reg.width as i32, t + reg.height as i32]);
                    } else {
                        st.sel = None;
                    }
                }
                let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_region_overlay(hwnd, st);
            LRESULT(0)
        }
        WM_DESTROY => {
            st.done = true;
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_region_overlay(hwnd: HWND, st: &mut RegionOverlayState) {
    let palette = Palette::new(true);
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let w = st.snap.width;
    let h = st.snap.height;

    unsafe {
        let back_dc = CreateCompatibleDC(Some(hdc));
        let src_dc = CreateCompatibleDC(Some(hdc));
        let old_back = SelectObject(back_dc, HGDIOBJ(st.snap.back_bmp.0));
        let old_src = SelectObject(src_dc, HGDIOBJ(st.snap.dim_bmp.0));
        let _ = BitBlt(back_dc, 0, 0, w, h, Some(src_dc), 0, 0, SRCCOPY);

        // Outline valid target area subtly if target is a window smaller than monitor
        let tgt = st.target_local_rect();
        if tgt.left > 0 || tgt.top > 0 || tgt.right < w || tgt.bottom < h {
            draw_gdi_rect(back_dc, tgt, colorref(palette.text_muted), 1);
        }

        st.apply_btn = RECT::default();
        st.cancel_btn = RECT::default();

        if let Some(s) = st.sel {
            let l = s[0].min(s[2]);
            let t = s[1].min(s[3]);
            let r = s[0].max(s[2]);
            let b = s[1].max(s[3]);
            let sw = (r - l).max(0);
            let sh = (b - t).max(0);
            if sw > 0 && sh > 0 {
                SelectObject(src_dc, HGDIOBJ(st.snap.bright_bmp.0));
                let _ = BitBlt(back_dc, l, t, sw, sh, Some(src_dc), l, t, SRCCOPY);
                draw_gdi_rect(back_dc, RECT { left: l, top: t, right: r, bottom: b }, colorref(palette.accent), st.px(2));

                // 8 handles
                let hs = st.px(4);
                let mx = (l + r) / 2;
                let my = (t + b) / 2;
                for (hx, hy) in [(l, t), (mx, t), (r, t), (r, my), (r, b), (mx, b), (l, b), (l, my)] {
                    let hr = RECT { left: hx - hs, top: hy - hs, right: hx + hs, bottom: hy + hs };
                    let brush = CreateSolidBrush(colorref(palette.accent));
                    FillRect(back_dc, &hr, brush);
                    let _ = DeleteObject(brush.into());
                }

                // Live dimension pill and action buttons
                if let Some(reg) = clamp_region_in_target(s, st.overlay_origin, st.target_bounds) {
                    let label = format!("{} x {}  ({}, {})", reg.width, reg.height, reg.x, reg.y);
                    let pill_w = st.px(190);
                    let pill_h = st.px(30);
                    let gap = st.px(8);
                    let btn_w = st.px(74);
                    let total_w = pill_w + gap + btn_w + gap + btn_w;
                    let px = l.clamp(st.px(12), (w - total_w - st.px(12)).max(st.px(12)));
                    let py = if b + pill_h + st.px(10) < h {
                        b + st.px(8)
                    } else if t - pill_h - st.px(10) > 0 {
                        t - pill_h - st.px(8)
                    } else {
                        t + st.px(8)
                    };
                    let pill = RECT { left: px, top: py, right: px + pill_w, bottom: py + pill_h };
                    draw_pill(back_dc, st.font, pill, &label, colorref(palette.window_bg), colorref(palette.text_primary), st.px(6));

                    let apply_r = RECT { left: pill.right + gap, top: py, right: pill.right + gap + btn_w, bottom: py + pill_h };
                    draw_pill(back_dc, st.font, apply_r, "Apply", colorref(palette.accent), colorref(palette.accent_fg), st.px(6));
                    st.apply_btn = apply_r;

                    let cancel_r = RECT { left: apply_r.right + gap, top: py, right: apply_r.right + gap + btn_w, bottom: py + pill_h };
                    draw_pill(back_dc, st.font, cancel_r, "Cancel", colorref(palette.control_bg), colorref(palette.text_primary), st.px(6));
                    st.cancel_btn = cancel_r;
                }
            }
        } else {
            let pw = st.px(360);
            let ph = st.px(34);
            let px = (w - pw) / 2;
            let py = st.px(24);
            let pill = RECT { left: px, top: py, right: px + pw, bottom: py + ph };
            draw_pill(back_dc, st.font, pill, "Drag to select region  |  Esc to cancel", colorref(palette.window_bg), colorref(palette.text_primary), st.px(8));
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(back_dc), 0, 0, SRCCOPY);
        SelectObject(src_dc, old_src);
        SelectObject(back_dc, old_back);
        let _ = DeleteDC(src_dc);
        let _ = DeleteDC(back_dc);
    }
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

#[derive(Clone, Debug)]
pub struct PickedWindow {
    pub title: String,
    pub exe: String,
}

#[derive(Clone)]
struct PickerTarget {
    title: String,
    exe: String,
    bounds: [i32; 4],
}

struct WindowPickerState {
    snap: SnapshotDib,
    origin: (i32, i32),
    dpi: u32,
    font: HFONT,
    targets: Vec<PickerTarget>,
    hovered_idx: Option<usize>,
    picked: Option<PickedWindow>,
    done: bool,
}

impl WindowPickerState {
    fn px(&self, dips: i32) -> i32 {
        (dips * self.dpi as i32 / 96).max(1)
    }
}

/// Lets the user point and click any visible window on screen to select it.
pub fn pick_window_on_screen() -> Option<PickedWindow> {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);

    let targets = enumerate_z_order_targets();
    let snap = SnapshotDib::capture(vx, vy, vw, vh)?;
    let font_h = -((13 * dpi as i32 / 96).max(11));
    let font = unsafe {
        CreateFontW(
            font_h, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        )
    };

    let mut state = Box::new(WindowPickerState {
        snap,
        origin: (vx, vy),
        dpi,
        font,
        targets,
        hovered_idx: None,
        picked: None,
        done: false,
    });

    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = w!("SlimFramesWindowPicker");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(picker_wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            PCWSTR::null(),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            Some(instance.into()),
            Some((&raw mut *state).cast()),
        )
    }
    .ok()?;

    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    let mut msg = MSG::default();
    while !state.done && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = unsafe { DeleteObject(state.font.into()) };
    state.picked
}

fn enumerate_z_order_targets() -> Vec<PickerTarget> {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible};

    struct Collect {
        own_pid: u32,
        out: Vec<PickerTarget>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let col = unsafe { &mut *(lparam.0 as *mut Collect) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
            return true.into();
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 || pid == col.own_pid {
            return true.into();
        }
        let mut cloaked = 0u32;
        if unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4) }.is_ok() && cloaked != 0 {
            return true.into();
        }
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len <= 0 {
            return true.into();
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title.trim().is_empty() {
            return true.into();
        }
        let Some(bounds) = crate::platform::capture::window_bounds(hwnd.0 as isize) else {
            return true.into();
        };
        if bounds[2] - bounds[0] < 32 || bounds[3] - bounds[1] < 32 {
            return true.into();
        }
        let exe = window_exe_name(pid).unwrap_or_default();
        col.out.push(PickerTarget { title, exe, bounds });
        true.into()
    }

    let mut collect = Collect { own_pid: std::process::id(), out: Vec::new() };
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&raw mut collect) as isize)) };
    collect.out
}

fn window_exe_name(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = [0u16; 512];
    let mut len = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &mut len) };
    let _ = unsafe { CloseHandle(process) };
    ok.ok()?;
    let p = std::path::PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
    Some(p.file_name()?.to_string_lossy().into_owned())
}

unsafe extern "system" fn picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = unsafe { &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
        return LRESULT(0);
    }
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowPickerState;
    let Some(st) = (unsafe { state_ptr.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if let Ok(cur) = unsafe { LoadCursorW(None, if st.hovered_idx.is_some() { IDC_HAND } else { IDC_ARROW }) } {
                unsafe { SetCursor(Some(cur)) };
            }
            LRESULT(1)
        }
        WM_KEYDOWN if wparam.0 as u32 == 0x1B => {
            st.done = true;
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            st.done = true;
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let sx = st.origin.0 + lx;
            let sy = st.origin.1 + ly;
            let next = st.targets.iter().position(|t| sx >= t.bounds[0] && sx <= t.bounds[2] && sy >= t.bounds[1] && sy <= t.bounds[3]);
            if next != st.hovered_idx {
                st.hovered_idx = next;
                let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(idx) = st.hovered_idx {
                let t = &st.targets[idx];
                st.picked = Some(PickedWindow { title: t.title.clone(), exe: t.exe.clone() });
                st.done = true;
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_window_picker(hwnd, st);
            LRESULT(0)
        }
        WM_DESTROY => {
            st.done = true;
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_window_picker(hwnd: HWND, st: &WindowPickerState) {
    let palette = Palette::new(true);
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let w = st.snap.width;
    let h = st.snap.height;

    unsafe {
        let back_dc = CreateCompatibleDC(Some(hdc));
        let src_dc = CreateCompatibleDC(Some(hdc));
        let old_back = SelectObject(back_dc, HGDIOBJ(st.snap.back_bmp.0));
        let old_src = SelectObject(src_dc, HGDIOBJ(st.snap.dim_bmp.0));
        let _ = BitBlt(back_dc, 0, 0, w, h, Some(src_dc), 0, 0, SRCCOPY);

        if let Some(idx) = st.hovered_idx {
            let t = &st.targets[idx];
            let l = (t.bounds[0] - st.origin.0).clamp(0, w);
            let top = (t.bounds[1] - st.origin.1).clamp(0, h);
            let r = (t.bounds[2] - st.origin.0).clamp(0, w);
            let b = (t.bounds[3] - st.origin.1).clamp(0, h);
            if r > l && b > top {
                SelectObject(src_dc, HGDIOBJ(st.snap.bright_bmp.0));
                let _ = BitBlt(back_dc, l, top, r - l, b - top, Some(src_dc), l, top, SRCCOPY);
                draw_gdi_rect(back_dc, RECT { left: l, top, right: r, bottom: b }, colorref(palette.accent), st.px(3));

                let pill_w = st.px(420).min((r - l).max(st.px(240)));
                let pill_h = st.px(30);
                let px = (l + st.px(10)).clamp(st.px(8), (w - pill_w - st.px(8)).max(st.px(8)));
                let py = (top + st.px(10)).clamp(st.px(8), (h - pill_h - st.px(8)).max(st.px(8)));
                let text = if t.exe.is_empty() { t.title.clone() } else { format!("{}  ({})", t.title, t.exe) };
                draw_pill(back_dc, st.font, RECT { left: px, top: py, right: px + pill_w, bottom: py + pill_h }, &text, colorref(palette.window_bg), colorref(palette.text_primary), st.px(6));
            }
        }

        let hint_w = st.px(340);
        let hint_h = st.px(32);
        let hint = RECT { left: (w - hint_w) / 2, top: st.px(20), right: (w + hint_w) / 2, bottom: st.px(20) + hint_h };
        draw_pill(back_dc, st.font, hint, "Click any window to select  |  Esc to cancel", colorref(palette.window_bg), colorref(palette.text_primary), st.px(8));

        let _ = BitBlt(hdc, 0, 0, w, h, Some(back_dc), 0, 0, SRCCOPY);
        SelectObject(src_dc, old_src);
        SelectObject(back_dc, old_back);
        let _ = DeleteDC(src_dc);
        let _ = DeleteDC(back_dc);
    }
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

fn point_in(r: RECT, x: i32, y: i32) -> bool {
    r.right > r.left && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

unsafe fn draw_gdi_rect(dc: HDC, r: RECT, color: COLORREF, thickness: i32) {
    unsafe {
        let pen: HPEN = CreatePen(PS_SOLID, thickness, color);
        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let _ = windows::Win32::Graphics::Gdi::Rectangle(dc, r.left, r.top, r.right, r.bottom);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}

unsafe fn draw_pill(dc: HDC, font: HFONT, r: RECT, text: &str, bg: COLORREF, fg: COLORREF, radius: i32) {
    unsafe {
        let brush: HBRUSH = CreateSolidBrush(bg);
        let pen: HPEN = CreatePen(PS_SOLID, 1, colorref(Palette::new(true).divider));
        let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(brush.into());

        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, fg);
        SetBkMode(dc, TRANSPARENT);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut tr = RECT { left: r.left + 8, right: r.right - 8, ..r };
        let fmt = if text.len() > 28 { DT_LEFT } else { DT_CENTER } | DT_SINGLELINE | DT_VCENTER;
        DrawTextW(dc, &mut wide, &mut tr, fmt);
        SelectObject(dc, old_font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_clamp_aligns_even_and_offsets_to_target() {
        let reg = clamp_region_in_target([101, 51, 500, 300], (-1920, 0), [-1820, 40, -540, 760]).unwrap();
        assert_eq!(reg, Region { x: 1, y: 11, width: 398, height: 248 });
    }

    #[test]
    fn tiny_drag_is_ignored() {
        assert_eq!(clamp_region_in_target([10, 10, 18, 18], (0, 0), [0, 0, 1920, 1080]), None);
    }
}
