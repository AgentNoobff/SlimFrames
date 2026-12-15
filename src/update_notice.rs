//! Persistent, capture-excluded desktop notification card for available updates.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetMonitorInfoW, HFONT, HGDIOBJ, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, OUT_DEFAULT_PRECIS, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, IDC_ARROW, IDC_HAND, LoadCursorW, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SetCursor,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT,
    WM_SETCURSOR, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};
use windows::core::w;

use crate::platform::sys;

const WM_APP_SYNC: u32 = WM_APP + 21;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeAction {
    UpdateNow,
    Dismiss,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NoticePayload {
    pub title: String,
    pub body: String,
    pub primary_label: String,
    pub primary_enabled: bool,
    pub secondary_label: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitArea {
    None,
    Close,
    Primary,
    Secondary,
}

pub struct UpdateNotice {
    hwnd: Arc<AtomicIsize>,
    running: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<NoticePayload>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    on_action: Arc<dyn Fn(NoticeAction) + Send + Sync>,
}

impl UpdateNotice {
    pub fn new(on_action: impl Fn(NoticeAction) + Send + Sync + 'static) -> Self {
        Self {
            hwnd: Arc::new(AtomicIsize::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            latest: Arc::new(Mutex::new(None)),
            thread: Mutex::new(None),
            on_action: Arc::new(on_action),
        }
    }

    pub fn show(&self, payload: NoticePayload) {
        if cfg!(test) {
            return;
        }
        *self.latest.lock().unwrap() = Some(payload);

        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 && self.running.load(Ordering::Acquire) {
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_SYNC, WPARAM(0), LPARAM(0)) };
            return;
        }

        let mut guard = self.thread.lock().unwrap();
        if let Some(old) = guard.take()
            && old.is_finished()
        {
            let _ = old.join();
        }
        if self.running.swap(true, Ordering::AcqRel) {
            let hwnd = self.hwnd.load(Ordering::Acquire);
            if hwnd != 0 {
                let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_SYNC, WPARAM(0), LPARAM(0)) };
            }
            return;
        }

        let hwnd_ref = self.hwnd.clone();
        let running_ref = self.running.clone();
        let latest_ref = self.latest.clone();
        let cb = self.on_action.clone();
        let handle = thread::Builder::new()
            .name("update-notice".into())
            .spawn(move || {
                let _ = run_notice_window(hwnd_ref, running_ref.clone(), latest_ref, cb);
                running_ref.store(false, Ordering::Release);
            })
            .ok();
        *guard = handle;
    }

    pub fn update_if_visible(&self, payload: NoticePayload) {
        if cfg!(test) {
            return;
        }
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 && self.running.load(Ordering::Acquire) {
            *self.latest.lock().unwrap() = Some(payload);
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_SYNC, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn close(&self) {
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for UpdateNotice {
    fn drop(&mut self) {
        self.close();
    }
}

struct NoticeState {
    dpi: i32,
    dark: bool,
    title_font: HFONT,
    body_font: HFONT,
    btn_font: HFONT,
    payload: NoticePayload,
    latest: Arc<Mutex<Option<NoticePayload>>>,
    on_action: Arc<dyn Fn(NoticeAction) + Send + Sync>,
    hover: HitArea,
    tracking_leave: bool,
    close_rect: RECT,
    primary_rect: RECT,
    secondary_rect: RECT,
}

impl Drop for NoticeState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.title_font.into());
            let _ = DeleteObject(self.body_font.into());
            let _ = DeleteObject(self.btn_font.into());
        }
    }
}

fn run_notice_window(
    hwnd_ref: Arc<AtomicIsize>,
    running_ref: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<NoticePayload>>>,
    on_action: Arc<dyn Fn(NoticeAction) + Send + Sync>,
) -> windows::core::Result<()> {
    sys::ensure_per_monitor_dpi();
    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = w!("SlimFramesUpdateNotice");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(notice_wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok()?;
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let dpi = dpi_x.max(96) as i32;
    let px = |pts: i32| pts * dpi / 96;

    let width = px(396);
    let height = px(136);
    let work = info.rcWork;
    let x = work.right - width - px(18);
    let y = work.bottom - height - px(18);

    let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class,
            w!("SlimFrames Update"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }?;

    let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
    let round = DWMWCP_ROUND;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const round).cast(),
            size_of_val(&round) as u32,
        )
    };

    let make_font = |pt: i32, weight: i32| unsafe {
        CreateFontW(
            -px(pt),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    };

    let payload = latest.lock().unwrap().clone().unwrap_or(NoticePayload {
        title: "SlimFrames Update Available".into(),
        body: "A new version is ready on GitHub.".into(),
        primary_label: "Update Now".into(),
        primary_enabled: true,
        secondary_label: "Later".into(),
    });

    let mut state = Box::new(NoticeState {
        dpi,
        dark: !sys::system_uses_light_theme(),
        title_font: make_font(15, 600),
        body_font: make_font(13, 400),
        btn_font: make_font(13, 600),
        payload,
        latest,
        on_action,
        hover: HitArea::None,
        tracking_leave: false,
        close_rect: RECT {
            left: width - px(34),
            top: px(10),
            right: width - px(10),
            bottom: px(34),
        },
        primary_rect: RECT {
            left: px(20),
            top: height - px(44),
            right: px(152),
            bottom: height - px(14),
        },
        secondary_rect: RECT {
            left: px(162),
            top: height - px(44),
            right: px(258),
            bottom: height - px(14),
        },
    });

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw mut *state).cast::<()>() as isize);
        hwnd_ref.store(hwnd.0 as isize, Ordering::Release);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    hwnd_ref.store(0, Ordering::Release);
    running_ref.store(false, Ordering::Release);
    drop(state);
    Ok(())
}

fn hit_test(st: &NoticeState, x: i32, y: i32) -> HitArea {
    let pt_in = |r: RECT| x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    if pt_in(st.close_rect) {
        HitArea::Close
    } else if st.payload.primary_enabled && pt_in(st.primary_rect) {
        HitArea::Primary
    } else if pt_in(st.secondary_rect) {
        HitArea::Secondary
    } else {
        HitArea::None
    }
}

fn paint_notice(st: &NoticeState, hwnd: HWND) {
    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);
    let px = |pts: i32| pts * st.dpi / 96;
    let rgb = |r: u8, g: u8, b: u8| COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16));

    let (bg, border, text_pri, text_sec, accent, accent_hover, accent_fg, ctrl_bg, ctrl_hover, ctrl_border, danger) =
        if st.dark {
            (
                rgb(0x18, 0x1C, 0x25),
                rgb(0x1F, 0xC7, 0xA9),
                rgb(0xF2, 0xF4, 0xF8),
                rgb(0xA6, 0xB0, 0xC2),
                rgb(0x1F, 0xC7, 0xA9),
                rgb(0x2B, 0xD8, 0xB9),
                rgb(0x09, 0x14, 0x12),
                rgb(0x25, 0x2B, 0x38),
                rgb(0x30, 0x38, 0x49),
                rgb(0x3B, 0x43, 0x54),
                rgb(0xEE, 0x47, 0x5E),
            )
        } else {
            (
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x0D, 0x9F, 0x86),
                rgb(0x14, 0x18, 0x21),
                rgb(0x4E, 0x58, 0x6B),
                rgb(0x0D, 0x9F, 0x86),
                rgb(0x0A, 0x8B, 0x75),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0xF1, 0xF3, 0xF7),
                rgb(0xE4, 0xE8, 0xF0),
                rgb(0xD0, 0xD6, 0xE2),
                rgb(0xD1, 0x2C, 0x43),
            )
        };

    let mut ps = Default::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));

            let bg_brush = CreateSolidBrush(bg);
            FillRect(mem, &rc, bg_brush);
            let _ = DeleteObject(bg_brush.into());

            // Left accent stripe so the banner stands out immediately.
            let stripe = RECT { left: 0, top: 0, right: px(5), bottom: h };
            let stripe_brush = CreateSolidBrush(accent);
            FillRect(mem, &stripe, stripe_brush);
            let _ = DeleteObject(stripe_brush.into());

            // Outer 2px border frame.
            let pen = CreatePen(PS_SOLID, px(2).max(1), border);
            let old_pen = SelectObject(mem, HGDIOBJ(pen.0));
            let null_brush = windows::Win32::Graphics::Gdi::GetStockObject(windows::Win32::Graphics::Gdi::NULL_BRUSH);
            let old_brush = SelectObject(mem, null_brush);
            let _ = windows::Win32::Graphics::Gdi::Rectangle(mem, 0, 0, w, h);
            SelectObject(mem, old_brush);
            SelectObject(mem, old_pen);
            let _ = DeleteObject(pen.into());

            SetBkMode(mem, TRANSPARENT);

            // Close X button
            if st.hover == HitArea::Close {
                let hb = CreateSolidBrush(ctrl_hover);
                let hp = CreatePen(PS_SOLID, 1, ctrl_hover);
                let op = SelectObject(mem, HGDIOBJ(hp.0));
                let ob = SelectObject(mem, HGDIOBJ(hb.0));
                let _ = RoundRect(mem, st.close_rect.left, st.close_rect.top, st.close_rect.right, st.close_rect.bottom, px(6), px(6));
                SelectObject(mem, ob);
                SelectObject(mem, op);
                let _ = DeleteObject(hp.into());
                let _ = DeleteObject(hb.into());
            }
            let x_pen = CreatePen(PS_SOLID, px(2).max(1), if st.hover == HitArea::Close { danger } else { text_sec });
            let op = SelectObject(mem, HGDIOBJ(x_pen.0));
            let pad = px(7);
            let _ = windows::Win32::Graphics::Gdi::MoveToEx(mem, st.close_rect.left + pad, st.close_rect.top + pad, None);
            let _ = windows::Win32::Graphics::Gdi::LineTo(mem, st.close_rect.right - pad, st.close_rect.bottom - pad);
            let _ = windows::Win32::Graphics::Gdi::MoveToEx(mem, st.close_rect.right - pad, st.close_rect.top + pad, None);
            let _ = windows::Win32::Graphics::Gdi::LineTo(mem, st.close_rect.left + pad, st.close_rect.bottom - pad);
            SelectObject(mem, op);
            let _ = DeleteObject(x_pen.into());

            // Title text
            let old_font = SelectObject(mem, HGDIOBJ(st.title_font.0));
            SetTextColor(mem, text_pri);
            let mut title_w: Vec<u16> = st.payload.title.encode_utf16().collect();
            let mut title_r = RECT {
                left: px(20),
                top: px(12),
                right: st.close_rect.left - px(8),
                bottom: px(36),
            };
            DrawTextW(mem, &mut title_w, &mut title_r, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

            // Body text
            SelectObject(mem, HGDIOBJ(st.body_font.0));
            SetTextColor(mem, text_sec);
            let mut body_w: Vec<u16> = st.payload.body.encode_utf16().collect();
            let mut body_r = RECT {
                left: px(20),
                top: px(38),
                right: w - px(16),
                bottom: px(84),
            };
            DrawTextW(mem, &mut body_w, &mut body_r, DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS);

            // Primary action button
            let pri_bg = if !st.payload.primary_enabled {
                ctrl_bg
            } else if st.hover == HitArea::Primary {
                accent_hover
            } else {
                accent
            };
            let pri_fg = if st.payload.primary_enabled { accent_fg } else { text_sec };
            let pb = CreateSolidBrush(pri_bg);
            let pp = CreatePen(PS_SOLID, 1, pri_bg);
            let op = SelectObject(mem, HGDIOBJ(pp.0));
            let ob = SelectObject(mem, HGDIOBJ(pb.0));
            let _ = RoundRect(mem, st.primary_rect.left, st.primary_rect.top, st.primary_rect.right, st.primary_rect.bottom, px(8), px(8));
            SelectObject(mem, ob);
            SelectObject(mem, op);
            let _ = DeleteObject(pp.into());
            let _ = DeleteObject(pb.into());

            SelectObject(mem, HGDIOBJ(st.btn_font.0));
            SetTextColor(mem, pri_fg);
            let mut pri_w: Vec<u16> = st.payload.primary_label.encode_utf16().collect();
            let mut pri_r = st.primary_rect;
            DrawTextW(mem, &mut pri_w, &mut pri_r, DT_CENTER | DT_SINGLELINE | DT_VCENTER);

            // Secondary dismiss button
            let sec_bg = if st.hover == HitArea::Secondary { ctrl_hover } else { ctrl_bg };
            let sb = CreateSolidBrush(sec_bg);
            let sp = CreatePen(PS_SOLID, 1, ctrl_border);
            let op = SelectObject(mem, HGDIOBJ(sp.0));
            let ob = SelectObject(mem, HGDIOBJ(sb.0));
            let _ = RoundRect(mem, st.secondary_rect.left, st.secondary_rect.top, st.secondary_rect.right, st.secondary_rect.bottom, px(8), px(8));
            SelectObject(mem, ob);
            SelectObject(mem, op);
            let _ = DeleteObject(sp.into());
            let _ = DeleteObject(sb.into());

            SetTextColor(mem, text_pri);
            let mut sec_w: Vec<u16> = st.payload.secondary_label.encode_utf16().collect();
            let mut sec_r = st.secondary_rect;
            DrawTextW(mem, &mut sec_w, &mut sec_r, DT_CENTER | DT_SINGLELINE | DT_VCENTER);

            SelectObject(mem, old_font);
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
    }

    let _ = unsafe { EndPaint(hwnd, &ps) };
}

unsafe extern "system" fn notice_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut NoticeState;
    let Some(st) = (unsafe { ptr.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_APP_SYNC => {
            if let Some(next) = st.latest.lock().unwrap().clone() {
                st.payload = next;
                st.dark = !sys::system_uses_light_theme();
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !st.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                st.tracking_leave = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let next = hit_test(st, x, y);
            if next != st.hover {
                st.hover = next;
                let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.tracking_leave = false;
            if st.hover != HitArea::None {
                st.hover = HitArea::None;
                let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) };
                let cur_id = if hit_test(st, pt.x, pt.y) != HitArea::None {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = unsafe { LoadCursorW(None, cur_id) } {
                    unsafe { SetCursor(Some(cur)) };
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            match hit_test(st, x, y) {
                HitArea::Primary => (st.on_action)(NoticeAction::UpdateNow),
                HitArea::Close | HitArea::Secondary => {
                    (st.on_action)(NoticeAction::Dismiss);
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                HitArea::None => {}
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_notice(st, hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
