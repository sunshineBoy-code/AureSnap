//! Read-only, non-activating preview outside the selected pixels.
use super::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, SetStretchBltMode, StretchDIBits, HALFTONE, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{CS_DBLCLKS, WM_LBUTTONDBLCLK};

const CLASS: PCWSTR = w!("HGPrismScrollPreview");

pub(super) fn monitor(region: RectI) -> Option<RectI> {
    let r = RECT {
        left: region.left,
        top: region.top,
        right: region.right,
        bottom: region.bottom,
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let screen = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(screen, &mut info).as_bool() {
            return None;
        }
    }
    let r = info.rcWork;
    Some(RectI::new(r.left, r.top, r.right, r.bottom))
}

fn position(r: RectI, bar: RectI, screen: RectI) -> Option<RectI> {
    let ui = BarScale((bar.width() * 96 + BAR_WIDTH / 2) / BAR_WIDTH);
    let gap = ui.px(12);
    let bounds = RectI::new(
        screen.left + 6,
        screen.top + 6,
        screen.right - 6,
        screen.bottom - 6,
    );
    let free = [
        RectI::new(r.right + gap, bounds.top, bounds.right, bounds.bottom),
        RectI::new(bounds.left, bounds.top, r.left - gap, bounds.bottom),
        RectI::new(bounds.left, r.bottom + gap, bounds.right, bounds.bottom),
        RectI::new(bounds.left, bounds.top, bounds.right, r.top - gap),
    ];
    for (side, space) in free.into_iter().enumerate() {
        if space.left >= space.right || space.top >= space.bottom {
            continue;
        }
        let space = space.intersect(&bounds);
        let w = space.width().min(ui.px(158));
        if w < ui.px(72) {
            continue;
        }
        let x = match side {
            0 => space.left,
            1 => space.right - w,
            _ => (r.right - w).clamp(space.left, space.right - w),
        };
        for (top, bottom) in [
            (space.top, space.bottom),
            (space.top, space.bottom.min(bar.top - gap)),
            (space.top.max(bar.bottom + gap), space.bottom),
        ] {
            let h = (bottom - top).min(ui.px(480));
            if h < ui.px(96) {
                continue;
            }
            let y = r.top.clamp(top, bottom - h);
            let rect = RectI::from_xywh(x, y, w, h);
            if rect.intersect(&bar).is_empty() && rect.intersect(&r).is_empty() {
                return Some(rect);
            }
        }
    }
    None
}

pub(super) unsafe fn create(
    instance: HINSTANCE,
    owner: HWND,
    region: RectI,
    bar: RectI,
    screen: RectI,
    state: *const RefCell<ScrollController>,
) -> HWND {
    let Some(rect) = position(region, bar, screen) else {
        return HWND::default();
    };
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(proc),
        hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    RegisterClassExW(&wc);
    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        CLASS,
        w!("长截图预览"),
        WS_POPUP,
        rect.left,
        rect.top,
        rect.width(),
        rect.height(),
        owner,
        None,
        instance,
        None,
    ) else {
        return HWND::default();
    };
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    hwnd
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ScrollController>;
    if state.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let cell = &*state;
    match msg {
        WM_LBUTTONDBLCLK => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.finish_with_image(FinishKind::Copy);
            }
        }
        theme::CHANGED => {
            let _ = InvalidateRect(hwnd, None, false);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            theme::backdrop(hwnd, dc);
            if let Ok(st) = cell.try_borrow() {
                if let Some(s) = &st.stitcher {
                    let (w, h) = s.dimensions();
                    if w > 0 && h > 0 {
                        let scale = ((rect.right - st.ui.px(12)) as f64 / w as f64)
                            .min((rect.bottom - st.ui.px(34)) as f64 / h as f64);
                        let width = ((w as f64 * scale) as i32).max(1);
                        let height = ((h as f64 * scale) as i32).max(1);
                        let info = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: w as i32,
                                biHeight: -(h as i32),
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB.0,
                                ..Default::default()
                            },
                            ..Default::default()
                        };
                        SetStretchBltMode(dc, HALFTONE);
                        StretchDIBits(
                            dc,
                            (rect.right - width) / 2,
                            st.ui.px(6),
                            width,
                            height,
                            0,
                            0,
                            w as i32,
                            h as i32,
                            Some(s.pixels().as_ptr().cast()),
                            &info,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                    }
                }
                let prev = SelectObject(dc, HGDIOBJ(st.font_btn.0 .0));
                let _ = SetBkMode(dc, TRANSPARENT);
                let _ = SetTextColor(dc, theme::color(theme::INK));
                rect.top = rect.bottom - st.ui.px(26);
                let mut label: Vec<_> = "双击复制".encode_utf16().collect();
                DrawTextW(
                    dc,
                    &mut label,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                SelectObject(dc, prev);
            }
            let _ = EndPaint(hwnd, &ps);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[test]
fn preview_avoids_capture_and_bar_on_either_edge() {
    let screen = RectI::new(-1280, 0, 0, 800);
    for x in [-1250, -800, -180] {
        let region = RectI::from_xywh(x, 100, 150, 90);
        let bar = compute_control_bar_rect(region, screen, BAR_WIDTH, BAR_HEIGHT);
        let p = position(region, bar, screen).unwrap();
        assert!(p.intersect(&region).is_empty() && p.intersect(&bar).is_empty());
        assert_eq!(p.intersect(&screen), p);
        if x == -800 {
            assert!(p.left > region.right);
        }
    }
    assert!(position(screen, screen, screen).is_none());
}
