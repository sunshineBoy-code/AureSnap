//! Opt-in desktop test: draw and scroll our own window, never send clicks to the desktop.
use super::*;
use std::cell::Cell;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_MOUSEWHEEL};

const TEST_POINT: isize = (148 << 16) | 148;

thread_local! {
    static UP: Cell<bool> = const {Cell::new(false)};
    static TICK: Cell<u32> = const {Cell::new(0)};
    static OFFSET: Cell<i32> = const {Cell::new(0)};
}

unsafe extern "system" fn test_window(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let tick = TICK.get() + 1;
            TICK.set(tick);
            if tick == 4 || tick == 7 {
                let _ = PostMessageW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    WPARAM(((if UP.get() { 120i16 } else { -120i16 }) as u16 as usize) << 16),
                    LPARAM(TEST_POINT),
                );
            }
            if tick == 11 {
                pointer::test_double_click(148, 148);
            }
            if tick >= 16 {
                PostQuitMessage(1);
            }
        }
        WM_MOUSEWHEEL => {
            if lp.0 == TEST_POINT {
                OFFSET.set(OFFSET.get() + if ((wp.0 >> 16) as i16) < 0 { 24 } else { -24 });
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            for row in 0..160 {
                let n = ((row + OFFSET.get()) as u32).wrapping_mul(2654435761);
                let brush = BrushGuard(CreateSolidBrush(COLORREF(n & 0xffffff)));
                FillRect(
                    dc,
                    &RECT {
                        left: 0,
                        right: 320,
                        top: row,
                        bottom: row + 1,
                    },
                    brush.0,
                );
            }
            let _ = EndPaint(hwnd, &ps);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[test]
#[ignore = "requires an interactive Windows desktop"]
fn scroll_desktop_small_selection() {
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None).unwrap());
        let class = w!("HGPrismScrollTest");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_window),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("HG Prism Test"),
            WS_POPUP,
            100,
            100,
            320,
            160,
            None,
            None,
            instance,
            None,
        )
        .unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let mut previous = None;
        for up in [false, true] {
            TICK.set(0);
            UP.set(up);
            OFFSET.set(if up { 48 } else { 0 });
            let _ = InvalidateRect(hwnd, None, false);
            assert_ne!(SetTimer(hwnd, 11, 250, None), 0);
            let result =
                run_scroll_capture(RectI::from_xywh(128, 128, 180, 80), &AppConfig::default());
            let _ = KillTimer(hwnd, 11);
            assert_eq!(OFFSET.get(), if up { 0 } else { 48 });
            let ScrollCaptureAction::CopyToClipboard(img) = result.unwrap() else {
                panic!("double click did not finish")
            };
            assert_eq!((img.width, img.height), (180, 128));
            if let Some(first) = previous {
                assert!(img.bgra == first, "direction changed pixels");
            }
            previous = Some(img.bgra);
        }
        let _ = DestroyWindow(hwnd);
    }
}
