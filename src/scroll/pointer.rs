//! The selection border is click-through. Consume only selection clicks and large
//! wheel steps inside a small selection, for the lifetime of this capture.
use super::*;
use std::cell::Cell;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, MSLLHOOKSTRUCT,
    SM_CXDOUBLECLK, SM_CYDOUBLECLK, WH_MOUSE_LL, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEWHEEL,
};

pub(super) const COPY: u32 = WM_APP + 411;
pub(super) const STEP: u32 = WM_APP + 412;
const OUR_STEP: usize = 0x48475052;

#[derive(Clone, Copy)]
struct Selection {
    region: RectI,
    bar: RectI,
    hwnd: HWND,
    last: Option<(i32, i32, u32)>,
    pressed: bool,
    complete: bool,
}
thread_local! {
    static ACTIVE: Cell<Option<Selection>> = const { Cell::new(None) };
}

pub(super) struct Guard(HHOOK);
impl Guard {
    pub(super) fn start(
        region: RectI,
        bar: RectI,
        hwnd: HWND,
        instance: HINSTANCE,
    ) -> Option<Self> {
        let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), instance, 0) }.ok()?;
        ACTIVE.set(Some(Selection {
            region,
            bar,
            hwnd,
            last: None,
            pressed: false,
            complete: false,
        }));
        Some(Self(hook))
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.set(None);
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEWHEEL) {
        if let Some(mut s) = ACTIVE.get() {
            let event = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let POINT { x, y } = event.pt;
            let inside = s.region.contains(x, y) && !s.bar.contains(x, y);
            match wp.0 as u32 {
                WM_LBUTTONDOWN if inside => {
                    s.complete = s.last.is_some_and(|(a, b, t)| {
                        event.time.wrapping_sub(t) <= GetDoubleClickTime()
                            && (a - x).abs() <= GetSystemMetrics(SM_CXDOUBLECLK) / 2
                            && (b - y).abs() <= GetSystemMetrics(SM_CYDOUBLECLK) / 2
                    });
                    s.last = Some((x, y, event.time));
                    s.pressed = true;
                    ACTIVE.set(Some(s));
                    return LRESULT(1);
                }
                WM_LBUTTONUP if s.pressed => {
                    s.pressed = false;
                    ACTIVE.set(Some(s));
                    if inside && s.complete {
                        let _ = PostMessageW(s.hwnd, COPY, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }
                WM_MOUSEWHEEL if inside && event.dwExtraInfo != OUR_STEP => {
                    let delta = (event.mouseData >> 16) as i16 as i32;
                    let step = step_size(s.region.height()).min(WHEEL_DELTA as i32);
                    if delta.abs() <= step {
                        let _ = PostMessageW(s.hwnd, STEP, WPARAM((delta > 0) as usize), LPARAM(0));
                    } else if PostMessageW(
                        s.hwnd,
                        STEP,
                        WPARAM((delta > 0) as usize),
                        LPARAM((delta.signum() * step) as isize),
                    )
                    .is_ok()
                    {
                        return LRESULT(1);
                    }
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

// Precision wheel units for short selections. Larger selections can advance up to three notches.
pub(super) fn step_size(height: i32) -> i32 {
    (height / 2).clamp(12, 3 * WHEEL_DELTA as i32)
}

pub(super) fn send(delta: i32) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                dwExtraInfo: OUR_STEP,
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

#[test]
fn short_regions_take_smaller_steps() {
    assert!(step_size(48) < step_size(120));
    assert!(step_size(120) < WHEEL_DELTA as i32);
    assert_eq!(step_size(1600), 360);
}

#[cfg(test)]
pub(super) unsafe fn test_double_click(x: i32, y: i32) {
    for (msg, t) in [
        (WM_LBUTTONDOWN, 1),
        (WM_LBUTTONUP, 2),
        (WM_LBUTTONDOWN, 3),
        (WM_LBUTTONUP, 4),
    ] {
        let event = MSLLHOOKSTRUCT {
            pt: POINT { x, y },
            time: t,
            ..Default::default()
        };
        mouse(0, WPARAM(msg as usize), LPARAM(&event as *const _ as isize));
    }
}
