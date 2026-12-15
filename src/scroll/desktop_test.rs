//! Opt-in desktop test: draw and scroll our own window, never send clicks to the desktop.
use super::*;
use std::cell::Cell;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_MOUSEWHEEL};

const TEST_POINT: isize = (148 << 16) | 148;

thread_local! {
    static UP: Cell<bool> = const {Cell::new(false)};
    static TICK: Cell<u32> = const {Cell::new(0)};
    static OFFSET: Cell<i32> = const {Cell::new(0)};
    pub(super) static FRAMES: Cell<usize> = const {Cell::new(0)};
    static SENT: Cell<usize> = const {Cell::new(0)};
}

unsafe extern "system" fn test_window(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let tick = TICK.get() + 1;
            TICK.set(tick);
            // Scroll immediately on entry. After that, wait for a real stitch,
            // so a slow compositor cannot turn this into a skipped-frame test.
            if SENT.get() == 0 || (SENT.get() == 1 && FRAMES.get() == 2) {
                SENT.set(SENT.get() + 1);
                let _ = PostMessageW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    WPARAM(((if UP.get() { 120i16 } else { -120i16 }) as u16 as usize) << 16),
                    LPARAM(TEST_POINT),
                );
            }
            if FRAMES.get() == 3 && SENT.get() == 2 {
                SENT.set(3);
                pointer::test_double_click(148, 148);
            }
            if tick >= 250 {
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
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            for row in 0..rect.bottom {
                let n = ((row + OFFSET.get()) as u32).wrapping_mul(2654435761);
                let brush = BrushGuard(CreateSolidBrush(COLORREF(n & 0xffffff)));
                FillRect(
                    dc,
                    &RECT {
                        left: 0,
                        right: rect.right,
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
    check_scroll(RectI::from_xywh(128, 128, 180, 80));
}

#[test]
#[ignore = "requires an interactive Windows desktop"]
fn scroll_desktop_toolbar_inside_selection() {
    let work = preview::monitor(RectI::from_xywh(128, 128, 180, 80)).unwrap();
    check_scroll(RectI::new(
        work.left + 12,
        work.top + 12,
        work.right - 12,
        work.bottom - 12,
    ));
}

fn check_scroll(region: RectI) {
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None).unwrap());
        let class = w!("AureSnapScrollTest");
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
            w!("AureSnap Test"),
            WS_POPUP,
            region.left - 8,
            region.top - 8,
            region.width() + 16,
            region.height() + 16,
            None,
            None,
            instance,
            None,
        )
        .unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let mut previous = None;
        for up in [false, true] {
            FRAMES.set(0);
            SENT.set(0);
            TICK.set(0);
            UP.set(up);
            OFFSET.set(if up { 48 } else { 0 });
            let _ = InvalidateRect(hwnd, None, false);
            assert!(windows::Win32::Graphics::Gdi::UpdateWindow(hwnd).as_bool());
            assert_ne!(SetTimer(hwnd, 11, 20, None), 0);
            let result = run_scroll_capture(region, &AppConfig::default());
            let _ = KillTimer(hwnd, 11);
            assert_eq!(
                FRAMES.get(),
                3,
                "up={up}, sent={}, ticks={}",
                SENT.get(),
                TICK.get()
            );
            assert_eq!(OFFSET.get(), if up { 0 } else { 48 });
            let ScrollCaptureAction::CopyToClipboard(img) = result.unwrap() else {
                panic!("double click did not finish")
            };
            assert_eq!(
                (img.width, img.height),
                (region.width() as u32, region.height() as u32 + 48)
            );
            for (y, row) in img.bgra.chunks_exact(img.stride()).enumerate() {
                let [r, g, b, _] = (y as u32 + 8).wrapping_mul(2654435761).to_le_bytes();
                if let Some(x) = row.as_chunks::<4>().0.iter().position(|p| p[..3] != [b, g, r]) {
                    panic!("wrong pixel up={up} x={x} y={y}");
                }
            }
            if let Some(first) = previous {
                assert!(img.bgra == first, "direction changed pixels");
            }
            previous = Some(img.bgra);
        }
        let _ = DestroyWindow(hwnd);
    }
}
