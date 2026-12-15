//! Shared window chrome and logical dialog coordinates. RGB values are 0xRRGGBB.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::core::w;
use windows::Win32::{
    Foundation::{BOOL, COLORREF, HWND, LPARAM, RECT, WPARAM},
    Graphics::{Dwm::*, Gdi::*},
    System::{Registry::*, Threading::GetCurrentThreadId},
    UI::{Controls::SetWindowTheme, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

static SYSTEM: AtomicBool = AtomicBool::new(true);
static DARK: AtomicBool = AtomicBool::new(false);
pub const CHANGED: u32 = WM_APP + 512;
pub const INK: u32 = 0x192538;
pub const MUTED: u32 = 0x536365;
pub const BG: u32 = 0xf5f2ea;
pub const SURFACE: u32 = 0xfffefa;
pub const LINE: u32 = 0xdadbd1;
pub const FIELD: u32 = 0xf4f6f1;
pub const ACCENT: u32 = 0x086960;
pub const PRESSED: u32 = 0x064e49;
pub const SIDE: u32 = 0x172337;
pub const GOLD: u32 = 0xffdc95;
pub const SHADOW: u32 = 0xe8e4da;
pub const TRACK: u32 = 0x9baba9;
pub const SELECTED_EDGE: u32 = 0x77b6aa;
pub const SELECTED: u32 = 0xdaf2ea;
pub const LINK: u32 = 0x075f55;
pub const WARN: u32 = 0xbb3548;

pub fn dark() -> bool {
    DARK.load(Relaxed)
}
pub fn rgb(value: u32) -> u32 {
    resolve(value, dark())
}
fn resolve(value: u32, dark: bool) -> u32 {
    if !dark {
        return value;
    }
    match value {
        INK => 0xf6f2e8,
        MUTED => 0xb3c5c5,
        BG => 0x101923,
        SURFACE => 0x1b2935,
        LINE => 0x394e54,
        FIELD => 0x13212c,
        SELECTED => 0x194640,
        LINK => 0x8ae3cb,
        ACCENT => 0x08776c,
        WARN => 0xff929d,
        SHADOW => 0x0a1019,
        SIDE => 0x0c1422,
        0xfff2e2 => 0x403022,
        0x995218 | 0x88450e => 0xffcf94,
        TRACK => 0x51686e,
        SELECTED_EDGE => 0x479384,
        _ => value,
    }
}
pub fn color(value: u32) -> COLORREF {
    COLORREF(rgb(value).swap_bytes() >> 8)
}

fn system_dark() -> bool {
    let mut light = 1u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut light as *mut u32).cast()),
            Some(&mut 4),
        )
        .is_ok()
            && light == 0
    }
}
pub fn set(mode: &str) {
    SYSTEM.store(!matches!(mode, "dark" | "light"), Relaxed);
    update(if SYSTEM.load(Relaxed) {
        system_dark()
    } else {
        mode == "dark"
    });
}
pub fn refresh() {
    if SYSTEM.load(Relaxed) {
        update(system_dark());
    }
}
fn update(dark: bool) {
    if DARK.swap(dark, Relaxed) != dark {
        unsafe extern "system" fn notify(hwnd: HWND, _: LPARAM) -> BOOL {
            let _ = PostMessageW(hwnd, CHANGED, WPARAM(0), LPARAM(0));
            BOOL(1)
        }
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(notify), LPARAM(0));
        }
    }
}
pub unsafe fn apply(hwnd: HWND) {
    let enabled = BOOL::from(dark());
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&enabled as *const BOOL).cast(),
        4,
    );
    unsafe extern "system" fn style(child: HWND, _: LPARAM) -> BOOL {
        let _ = SetWindowTheme(
            child,
            if dark() {
                w!("DarkMode_Explorer")
            } else {
                w!("Explorer")
            },
            None,
        );
        BOOL(1)
    }
    let _ = EnumChildWindows(hwnd, Some(style), LPARAM(0));
    let _ = RedrawWindow(
        hwnd,
        None,
        None,
        RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
    );
}
pub unsafe fn brush(dc: HDC, bg: u32, ink: u32) -> HBRUSH {
    SetTextColor(dc, color(ink));
    SetBkColor(dc, color(bg));
    SetDCBrushColor(dc, color(bg));
    HBRUSH(GetStockObject(DC_BRUSH).0)
}

pub unsafe fn bounds(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    r
}
pub fn scale(client: RECT, size: (u16, u16), x: i32, y: i32, w: i32, h: i32) -> RECT {
    let px = |v: i32, n: i32, d: u16| (v * n + d as i32 / 2) / d as i32;
    RECT {
        left: px(x, client.right, size.0),
        top: px(y, client.bottom, size.1),
        right: px(x + w, client.right, size.0),
        bottom: px(y + h, client.bottom, size.1),
    }
}
unsafe fn work(hwnd: HWND) -> RECT {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
    info.rcWork
}
pub unsafe fn fit(hwnd: HWND, mut r: RECT) {
    let area = work(hwnd);
    if area.right <= area.left {
        return;
    }
    let width = (r.right - r.left).min(area.right - area.left);
    let height = (r.bottom - r.top).min(area.bottom - area.top);
    r.left = r.left.clamp(area.left, area.right - width);
    r.top = r.top.clamp(area.top, area.bottom - height);
    let _ = SetWindowPos(
        hwnd,
        None,
        r.left,
        r.top,
        width,
        height,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
}
pub unsafe fn initialize(hwnd: HWND) {
    apply(hwnd);
    let mut r = RECT::default();
    if GetWindowRect(hwnd, &mut r).is_ok() {
        fit(hwnd, r);
    }
}
pub unsafe fn minimum(hwnd: HWND, lp: LPARAM, w: i32, h: i32) {
    let area = work(hwnd);
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let p = &mut (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize;
    p.x = (w * dpi / 96).min(area.right - area.left);
    p.y = (h * dpi / 96).min(area.bottom - area.top);
}

pub type AddControl<'a> = dyn FnMut(i32, u16, i32, [u16; 4], &str) + 'a;

pub unsafe fn dialog(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    size: (u16, u16),
    controls: impl FnOnce(&mut AddControl<'_>),
) -> Option<isize> {
    match msg {
        WM_INITDIALOG => {
            use windows::Win32::UI::HiDpi::{
                SetDialogDpiChangeBehavior, DDC_DISABLE_CONTROL_RELAYOUT,
            };
            // Windows scales the dialog font. Child bounds always come from the original units.
            let _ = SetDialogDpiChangeBehavior(
                hwnd,
                DDC_DISABLE_CONTROL_RELAYOUT,
                DDC_DISABLE_CONTROL_RELAYOUT,
            );
            initialize(hwnd);
            SendMessageW(hwnd, WM_SIZE, WPARAM(0), LPARAM(0));
        }
        CHANGED => apply(hwnd),
        WM_GETMINMAXINFO => {
            minimum(hwnd, lp, size.0 as i32 * 3 / 2, size.1 as i32 * 5 / 3 + 36);
            return Some(1);
        }
        WM_SIZE if wp.0 != SIZE_MINIMIZED as usize => {
            let client = bounds(hwnd);
            controls(&mut |id, _, _, [x, y, w, h], _| {
                if let Ok(child) = GetDlgItem(hwnd, id) {
                    let r = scale(client, size, x.into(), y.into(), w.into(), h.into());
                    let _ = SetWindowPos(
                        child,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            });
            let _ = RedrawWindow(
                hwnd,
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
        _ => {}
    }
    None
}
pub unsafe fn auxiliary(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODT_BUTTON};
    match msg {
        WM_DRAWITEM if (*(lp.0 as *const DRAWITEMSTRUCT)).CtlType == ODT_BUTTON => {
            Some(super::settings::paint::action(hwnd, lp, 1))
        }
        WM_CTLCOLORDLG | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT
        | WM_CTLCOLORBTN => {
            let field = matches!(msg, WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT)
                || (msg == WM_CTLCOLORSTATIC
                    && GetWindowLongW(HWND(lp.0 as _), GWL_STYLE) & ES_MULTILINE != 0);
            Some(brush(HDC(wp.0 as _), if field { SURFACE } else { BG }, INK).0 as isize)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_contrast_in_both_modes() {
        fn luminance(rgb: u32) -> f64 {
            let channel = |shift: u32| {
                let c = ((rgb >> shift) & 255) as f64 / 255.;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        }
        for dark in [false, true] {
            for (fg, bg) in [
                (INK, FIELD),
                (MUTED, BG),
                (LINK, SELECTED),
                (INK, SURFACE),
                (0xffffff, ACCENT),
                (0xffffff, PRESSED),
                (GOLD, SIDE),
            ] {
                let a = luminance(resolve(fg, dark));
                let b = luminance(resolve(bg, dark));
                assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
            }
        }
    }
}
