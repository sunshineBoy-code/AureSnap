//! Native Win32 Hotkey Settings Window (`AureSnap — 快捷键设置`).
//!
//! Provides a single-instance, DPI-aware modeless window allowing users to record
//! custom global and overlay/feature hotkeys, reset individual or all bindings to
//! factory defaults, validate conflicts, persist to `config.toml`, and notify the
//! main controller window to reload hotkeys immediately.

use super::theme;
use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, FillRect, GetMonitorInfoW, InvalidateRect, MonitorFromPoint,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL,
    FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_CTLCOLORBTN, WM_CTLCOLORLISTBOX, WM_DPICHANGED, WM_GETMINMAXINFO,
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos,
    GetParent, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, HideCaret, IsIconic,
    IsWindow, LoadCursorW, MessageBoxW, MoveWindow, PostMessageW, RegisterClassExW, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow, BS_OWNERDRAW, CS_HREDRAW,
    CS_VREDRAW, ES_CENTER, ES_READONLY, GWLP_ID, GWLP_USERDATA, GWLP_WNDPROC, HMENU, IDC_ARROW,
    MB_ICONWARNING, MB_OK, SW_RESTORE, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DEADCHAR, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_NCDESTROY, WM_SETFOCUS, WM_SETFONT, WM_SIZE,
    WM_SYSCHAR, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WNDCLASSEXW, WNDPROC, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};

use crate::config::{
    find_hotkey_conflicts, format_hotkey, parse_hotkey, AppConfig, MOD_ALT, MOD_CONTROL,
    MOD_SHIFT, MOD_WIN,
};

const HOTKEY_WINDOW_CLASS: PCWSTR = w!("HgJietuHotkeySettingsWindow");

/// Total number of configurable hotkey rows (3 global + 9 overlay/feature).
pub(crate) const HOTKEY_ROW_COUNT: usize = 12;
const GLOBAL_ROW_COUNT: usize = 3;

const IDC_INPUT_BASE: usize = 1000;
const IDC_BTN_RESET_ALL: usize = 2001;
const IDC_BTN_SAVE: usize = 2002;
const IDC_BTN_CANCEL: usize = 2003;

const BN_CLICKED_CODE: usize = 0;

/// Base logical window dimensions at 96 DPI.
const BASE_WIDTH: i32 = 500;
const BASE_HEIGHT: i32 = 596;

/// Single-instance active window handle (0 when no settings window is open).
static ACTIVE_WINDOW_HWND: AtomicUsize = AtomicUsize::new(0);
static REGISTER_CLASS_ONCE: Once = Once::new();
static ORIG_RECORDER_WNDPROC: AtomicUsize = AtomicUsize::new(0);
static ORIG_BUTTON_WNDPROC: AtomicUsize = AtomicUsize::new(0);

/// Metadata describing one hotkey row in the settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HotkeyField {
    Capture,
    Scroll,
    Pin,
    Ocr,
    Translate,
    OverlayScroll,
    CopyColor,
    OverlayCopy,
    OverlaySave,
    OverlayPin,
    Undo,
    Redo,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct HotkeyRowSpec {
    pub field: HotkeyField,
    pub label: &'static str,
}

pub(crate) const HOTKEY_ROWS: [HotkeyRowSpec; HOTKEY_ROW_COUNT] = [
    // Global hotkeys (0..3)
    HotkeyRowSpec {
        field: HotkeyField::Capture,
        label: "极速截图",
    },
    HotkeyRowSpec {
        field: HotkeyField::Scroll,
        label: "滚动长截图",
    },
    HotkeyRowSpec {
        field: HotkeyField::Pin,
        label: "剪贴板贴图",
    },
    // Overlay & feature hotkeys (3..12)
    HotkeyRowSpec {
        field: HotkeyField::Ocr,
        label: "OCR 文字识别",
    },
    HotkeyRowSpec {
        field: HotkeyField::Translate,
        label: "OCR 并翻译",
    },
    HotkeyRowSpec {
        field: HotkeyField::OverlayScroll,
        label: "选区转长截图",
    },
    HotkeyRowSpec {
        field: HotkeyField::CopyColor,
        label: "复制像素色值",
    },
    HotkeyRowSpec {
        field: HotkeyField::OverlayCopy,
        label: "复制截图",
    },
    HotkeyRowSpec {
        field: HotkeyField::OverlaySave,
        label: "保存截图",
    },
    HotkeyRowSpec {
        field: HotkeyField::OverlayPin,
        label: "选区转为贴图",
    },
    HotkeyRowSpec {
        field: HotkeyField::Undo,
        label: "标注撤销",
    },
    HotkeyRowSpec {
        field: HotkeyField::Redo,
        label: "标注重做",
    },
];

impl HotkeyField {
    pub(crate) fn read_from(self, cfg: &AppConfig) -> &str {
        match self {
            HotkeyField::Capture => &cfg.capture_hotkey,
            HotkeyField::Scroll => &cfg.scroll_hotkey,
            HotkeyField::Pin => &cfg.pin_hotkey,
            HotkeyField::Ocr => &cfg.ocr_hotkey,
            HotkeyField::Translate => &cfg.translate_hotkey,
            HotkeyField::OverlayScroll => &cfg.overlay_scroll_hotkey,
            HotkeyField::CopyColor => &cfg.copy_color_hotkey,
            HotkeyField::OverlayCopy => &cfg.overlay_copy_hotkey,
            HotkeyField::OverlaySave => &cfg.overlay_save_hotkey,
            HotkeyField::OverlayPin => &cfg.overlay_pin_hotkey,
            HotkeyField::Undo => &cfg.undo_hotkey,
            HotkeyField::Redo => &cfg.redo_hotkey,
        }
    }

    pub(crate) fn write_to(self, cfg: &mut AppConfig, value: String) {
        match self {
            HotkeyField::Capture => cfg.capture_hotkey = value,
            HotkeyField::Scroll => cfg.scroll_hotkey = value,
            HotkeyField::Pin => cfg.pin_hotkey = value,
            HotkeyField::Ocr => cfg.ocr_hotkey = value,
            HotkeyField::Translate => cfg.translate_hotkey = value,
            HotkeyField::OverlayScroll => cfg.overlay_scroll_hotkey = value,
            HotkeyField::CopyColor => cfg.copy_color_hotkey = value,
            HotkeyField::OverlayCopy => cfg.overlay_copy_hotkey = value,
            HotkeyField::OverlaySave => cfg.overlay_save_hotkey = value,
            HotkeyField::OverlayPin => cfg.overlay_pin_hotkey = value,
            HotkeyField::Undo => cfg.undo_hotkey = value,
            HotkeyField::Redo => cfg.redo_hotkey = value,
        }
    }
}

/// Extracts all 12 hotkey strings in `HOTKEY_ROWS` order from an `AppConfig`.
pub(crate) fn extract_form_values(cfg: &AppConfig) -> [String; HOTKEY_ROW_COUNT] {
    std::array::from_fn(|i| HOTKEY_ROWS[i].field.read_from(cfg).to_string())
}

/// Applies 12 form values onto a cloned `AppConfig`, trimming whitespace and canonicalizing
/// valid hotkeys where possible. Returns `Err(message)` if any hotkey is invalid or conflicts.
pub(crate) fn apply_and_validate_form(
    base: &AppConfig,
    values: &[String; HOTKEY_ROW_COUNT],
) -> Result<AppConfig, String> {
    let mut updated = base.clone();

    for (idx, row) in HOTKEY_ROWS.iter().enumerate() {
        let raw = values[idx].trim();
        let Some((mods, vk)) = parse_hotkey(raw) else {
            return Err(format!(
                "「{}」的快捷键「{}」无效，请重新录制有效的组合键。",
                row.label, raw
            ));
        };
        let canonical = format_hotkey(mods, vk).unwrap_or_else(|| raw.to_string());
        row.field.write_to(&mut updated, canonical);
    }

    let conflicts = find_hotkey_conflicts(&updated);
    if !conflicts.is_empty() {
        let lines: Vec<String> = conflicts
            .iter()
            .map(|(a, b, key)| format!("• 「{}」与「{}」均设置为 {}", a, b, key))
            .collect();
        return Err(format!(
            "检测到快捷键冲突，请修改后再保存：\n\n{}",
            lines.join("\n")
        ));
    }

    Ok(updated)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ControlRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HotkeyWindowLayout {
    pub global_header: ControlRect,
    pub feature_header: ControlRect,
    pub labels: [ControlRect; HOTKEY_ROW_COUNT],
    pub inputs: [ControlRect; HOTKEY_ROW_COUNT],
    pub hint_label: ControlRect,
    pub buttons: [ControlRect; 3],
}

// Keep the recorder legible when Windows caps the outer size to the work area.
fn fitted_dpi(w: i32, h: i32, dpi: u32) -> u32 {
    dpi.min((w.max(0) as u32 * 96 / 380).min(h.max(0) as u32 * 96 / 405))
        .max(96)
}

pub(crate) fn compute_layout(client_w: i32, client_h: i32, dpi: u32) -> HotkeyWindowLayout {
    let dpi = fitted_dpi(client_w, client_h, dpi);
    let scale = |px: i32| ((px as i64 * dpi.max(96) as i64 + 48) / 96) as i32;

    let cw = client_w.max(scale(360));
    let ch = client_h;
    // On short work areas spend less of the available height on row gaps.
    let compact = ch < scale(500);
    let spacing = |normal, small| scale(if compact { small } else { normal });
    let pad_x = scale(18);
    let pad_y = spacing(14, 5);
    let content_w = (cw - pad_x * 2).max(scale(260));

    let header_h = scale(22);
    let header_gap = spacing(6, 2);
    let section_gap = spacing(12, 4);
    let row_gap = spacing(6, 2);
    let hint_h = scale(20);
    let hint_gap = spacing(8, 3);
    let btn_gap_y = spacing(10, 4);
    let btn_h = spacing(32, 28);

    // Compute row height dynamically so all 12 rows fit cleanly inside the client area.
    let fixed_h = pad_y * 2
        + header_h * 2
        + header_gap * 2
        + section_gap
        + row_gap * (HOTKEY_ROW_COUNT as i32 - 2)
        + hint_gap
        + hint_h
        + btn_gap_y
        + btn_h;
    let avail_rows_h = (ch - fixed_h).max(0);
    let row_h = (avail_rows_h / HOTKEY_ROW_COUNT as i32).min(scale(30));

    let input_w = (content_w * 46 / 100).clamp(scale(140), scale(220));
    let col_gap = scale(12);
    let label_w = (content_w - input_w - col_gap).max(scale(100));
    let input_x = pad_x + label_w + col_gap;

    let empty = ControlRect {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };
    let mut labels = [empty; HOTKEY_ROW_COUNT];
    let mut inputs = [empty; HOTKEY_ROW_COUNT];

    let mut y = pad_y;
    let global_header = ControlRect {
        x: pad_x,
        y,
        w: content_w,
        h: header_h,
    };
    y += header_h + header_gap;

    for i in 0..GLOBAL_ROW_COUNT {
        labels[i] = ControlRect {
            x: pad_x,
            y: y + scale(3),
            w: label_w,
            h: row_h - scale(3),
        };
        inputs[i] = ControlRect {
            x: input_x,
            y,
            w: input_w,
            h: row_h,
        };
        y += row_h + if i + 1 < GLOBAL_ROW_COUNT { row_gap } else { 0 };
    }

    y += section_gap;
    let feature_header = ControlRect {
        x: pad_x,
        y,
        w: content_w,
        h: header_h,
    };
    y += header_h + header_gap;

    for i in GLOBAL_ROW_COUNT..HOTKEY_ROW_COUNT {
        labels[i] = ControlRect {
            x: pad_x,
            y: y + scale(3),
            w: label_w,
            h: row_h - scale(3),
        };
        inputs[i] = ControlRect {
            x: input_x,
            y,
            w: input_w,
            h: row_h,
        };
        y += row_h + if i + 1 < HOTKEY_ROW_COUNT { row_gap } else { 0 };
    }

    y += hint_gap;
    let hint_label = ControlRect {
        x: pad_x,
        y,
        w: content_w,
        h: hint_h,
    };

    let btn_y = (ch - pad_y - btn_h).max(y + hint_h + btn_gap_y);
    let btn_gap_x = scale(10);
    let reset_w = scale(116);
    let cancel_w = scale(84);
    let save_w = scale(112);

    let buttons = [
        ControlRect {
            x: pad_x,
            y: btn_y,
            w: reset_w,
            h: btn_h,
        },
        ControlRect {
            x: pad_x + content_w - cancel_w - btn_gap_x - save_w,
            y: btn_y,
            w: save_w,
            h: btn_h,
        },
        ControlRect {
            x: pad_x + content_w - cancel_w,
            y: btn_y,
            w: cancel_w,
            h: btn_h,
        },
    ];

    HotkeyWindowLayout {
        global_header,
        feature_header,
        labels,
        inputs,
        hint_label,
        buttons,
    }
}

#[derive(Clone, Copy)]
struct ChildHandles {
    global_header: HWND,
    feature_header: HWND,
    labels: [HWND; HOTKEY_ROW_COUNT],
    inputs: [HWND; HOTKEY_ROW_COUNT],
    hint_label: HWND,
    buttons: [HWND; 3],
}

struct HotkeyWindowState {
    owner_hwnd: HWND,
    children: ChildHandles,
    focused_input: HWND,
    body_font: HFONT,
    section_font: HFONT,
    hint_font: HFONT,
}

impl Drop for HotkeyWindowState {
    fn drop(&mut self) {
        unsafe {
            for font in [self.body_font, self.section_font, self.hint_font] {
                if !font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_window_text_utf8(hwnd: HWND, text: &str) {
    if hwnd.is_invalid() {
        return;
    }
    let wide = to_wide_null(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

fn get_window_text_utf8(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

pub(super) fn create_ui_font(dpi: u32, height_96: i32, weight: i32) -> HFONT {
    let scaled_h = -((height_96 * dpi.max(96) as i32 + 48) / 96);
    unsafe {
        CreateFontW(
            scaled_h,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

fn apply_font(hwnd: HWND, font: HFONT) {
    if !hwnd.is_invalid() && !font.is_invalid() {
        unsafe {
            let _ = SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
}

fn move_control(hwnd: HWND, rect: ControlRect) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = MoveWindow(hwnd, rect.x, rect.y, rect.w, rect.h, true);
        }
    }
}

fn layout_controls(hwnd: HWND, children: ChildHandles) {
    let mut rc = RECT::default();
    unsafe {
        if GetClientRect(hwnd, &mut rc).is_err() {
            return;
        }
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let layout = compute_layout(rc.right - rc.left, rc.bottom - rc.top, dpi);

    move_control(children.global_header, layout.global_header);
    move_control(children.feature_header, layout.feature_header);
    for i in 0..HOTKEY_ROW_COUNT {
        move_control(children.labels[i], layout.labels[i]);
        move_control(children.inputs[i], layout.inputs[i]);
    }
    move_control(children.hint_label, layout.hint_label);
    for (btn, rect) in children.buttons.iter().zip(layout.buttons.iter()) {
        move_control(*btn, *rect);
    }
}

fn current_modifier_mask() -> u32 {
    unsafe {
        let mut mods = 0u32;
        if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
            mods |= MOD_CONTROL;
        }
        if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 {
            mods |= MOD_ALT;
        }
        if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
            mods |= MOD_SHIFT;
        }
        if ((GetKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
            || ((GetKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0)
        {
            mods |= MOD_WIN;
        }
        mods
    }
}

fn subclass_child(child: HWND, storage: &AtomicUsize, proc_fn: WNDPROC) {
    if child.is_invalid() {
        return;
    }
    unsafe {
        let prev = SetWindowLongPtrW(
            child,
            GWLP_WNDPROC,
            proc_fn.map(|f| f as usize).unwrap_or(0) as isize,
        ) as usize;
        if prev != 0 {
            let _ = storage.compare_exchange(0, prev, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

fn notify_parent_focus(child: HWND, focused: bool) {
    unsafe {
        let Ok(parent) = GetParent(child) else {
            return;
        };
        if parent.is_invalid() {
            return;
        }
        let state_ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const RefCell<HotkeyWindowState>;
        if state_ptr.is_null() {
            return;
        }
        let cell = &*state_ptr;
        if let Ok(mut st) = cell.try_borrow_mut() {
            if focused {
                st.focused_input = child;
            } else if st.focused_input == child {
                st.focused_input = HWND::default();
            }
        }
        let _ = InvalidateRect(child, None, true);
    }
}

unsafe extern "system" fn recorder_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SETFOCUS => {
            notify_parent_focus(hwnd, true);
            let res = call_orig_proc(&ORIG_RECORDER_WNDPROC, hwnd, msg, wparam, lparam);
            let _ = HideCaret(hwnd);
            return res;
        }
        WM_KILLFOCUS => {
            notify_parent_focus(hwnd, false);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u32;
            let mods = current_modifier_mask();

            // Standalone Escape closes the settings window without saving.
            if vk == VK_ESCAPE.0 as u32 && mods == 0 {
                if let Ok(parent) = GetParent(hwnd) {
                    if !parent.is_invalid() {
                        let _ = PostMessageW(parent, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }

            // Standalone Backspace or Delete resets this single field to its factory default.
            if mods == 0 && (vk == VK_BACK.0 as u32 || vk == VK_DELETE.0 as u32) {
                let ctrl_id = GetWindowLongPtrW(hwnd, GWLP_ID) as usize;
                if (IDC_INPUT_BASE..IDC_INPUT_BASE + HOTKEY_ROW_COUNT).contains(&ctrl_id) {
                    let row_idx = ctrl_id - IDC_INPUT_BASE;
                    let defaults = AppConfig::default();
                    let default_val = HOTKEY_ROWS[row_idx].field.read_from(&defaults);
                    set_window_text_utf8(hwnd, default_val);
                }
                return LRESULT(0);
            }

            // Record any valid key combination (bare modifier keys return None and are ignored).
            if let Some(formatted) = format_hotkey(mods, vk) {
                set_window_text_utf8(hwnd, &formatted);
            }
            return LRESULT(0);
        }
        WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR => {
            // Swallow character messages so no Windows beep or Alt menu activation occurs.
            return LRESULT(0);
        }
        _ => {}
    }

    call_orig_proc(&ORIG_RECORDER_WNDPROC, hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn button_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN && wparam.0 as u16 == VK_ESCAPE.0 {
        if let Ok(parent) = GetParent(hwnd) {
            if !parent.is_invalid() {
                let _ = PostMessageW(parent, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        return LRESULT(0);
    }
    call_orig_proc(&ORIG_BUTTON_WNDPROC, hwnd, msg, wparam, lparam)
}

unsafe fn call_orig_proc(
    storage: &AtomicUsize,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig = storage.load(Ordering::Acquire);
    if orig != 0 {
        let prev: WNDPROC = Some(std::mem::transmute::<
            usize,
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(orig));
        CallWindowProcW(prev, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn ensure_window_class_registered() {
    REGISTER_CLASS_ONCE.call_once(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hotkey_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszClassName: HOTKEY_WINDOW_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn centered_window_origin(win_w: i32, win_h: i32) -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let work_w = work.right - work.left;
            let work_h = work.bottom - work.top;
            let x = work.left + (work_w - win_w) / 2;
            let y = work.top + (work_h - win_h) / 2;
            return (
                x.clamp(work.left, (work.right - win_w).max(work.left)),
                y.clamp(work.top, (work.bottom - win_h).max(work.top)),
            );
        }
    }
    (pt.x - win_w / 2, pt.y - win_h / 2)
}

fn show_warning_box(owner: HWND, message: &str) {
    let text_w = to_wide_null(message);
    unsafe {
        let _ = MessageBoxW(
            owner,
            PCWSTR(text_w.as_ptr()),
            w!("AureSnap — 快捷键设置"),
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// Opens the single-instance modeless Win32 Hotkey Settings window centered on the active monitor.
///
/// If an instance is already open, it is restored and brought to the foreground instead of
/// creating a duplicate window.
pub fn show_hotkey_settings_window(owner_hwnd: HWND, current_config: AppConfig) {
    let existing_raw = ACTIVE_WINDOW_HWND.load(Ordering::Acquire);
    if existing_raw != 0 {
        let existing = HWND(existing_raw as *mut c_void);
        if unsafe { IsWindow(existing).as_bool() } {
            unsafe {
                if IsIconic(existing).as_bool() {
                    let _ = ShowWindow(existing, SW_RESTORE);
                } else {
                    let _ = ShowWindow(existing, SW_SHOWNORMAL);
                }
                let _ = SetForegroundWindow(existing);
            }
            return;
        }
        ACTIVE_WINDOW_HWND.store(0, Ordering::Release);
    }

    ensure_window_class_registered();

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let (init_x, init_y) = centered_window_origin(BASE_WIDTH, BASE_HEIGHT);
    let win_style = windows::Win32::UI::WindowsAndMessaging::WS_THICKFRAME
        | WS_OVERLAPPED
        | WS_CAPTION
        | WS_SYSMENU
        | WS_MINIMIZEBOX
        | WS_CLIPCHILDREN;

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HOTKEY_WINDOW_CLASS,
            w!("AureSnap — 快捷键设置"),
            win_style,
            init_x,
            init_y,
            BASE_WIDTH,
            BASE_HEIGHT,
            HWND::default(),
            None,
            hinstance,
            None,
        )
    };

    let hwnd = match hwnd {
        Ok(h) if !h.is_invalid() => h,
        _ => return,
    };

    ACTIVE_WINDOW_HWND.store(hwnd.0 as usize, Ordering::Release);

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    if dpi != 96 {
        let scaled_w = (BASE_WIDTH as i64 * dpi as i64 / 96) as i32;
        let scaled_h = (BASE_HEIGHT as i64 * dpi as i64 / 96) as i32;
        let (cx, cy) = centered_window_origin(scaled_w, scaled_h);
        unsafe {
            let _ = MoveWindow(hwnd, cx, cy, scaled_w, scaled_h, false);
        }
    }

    let client = unsafe {
        theme::initialize(hwnd);
        theme::bounds(hwnd)
    };
    let dpi = fitted_dpi(client.right, client.bottom, dpi);
    let body_font = create_ui_font(dpi, 14, FW_NORMAL.0 as i32);
    let section_font = create_ui_font(dpi, 14, FW_SEMIBOLD.0 as i32);
    let hint_font = create_ui_font(dpi, 12, FW_NORMAL.0 as i32);

    let global_header = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("全局快捷键"),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            100,
            20,
            hwnd,
            None,
            hinstance,
            None,
        )
        .unwrap_or_default()
    };
    apply_font(global_header, section_font);

    let feature_header = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("截图与贴图功能快捷键"),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            100,
            20,
            hwnd,
            None,
            hinstance,
            None,
        )
        .unwrap_or_default()
    };
    apply_font(feature_header, section_font);

    let initial_values = extract_form_values(&current_config);
    let recorder_style = WINDOW_STYLE(
        WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | ES_READONLY as u32 | ES_CENTER as u32,
    );

    let mut labels = [HWND::default(); HOTKEY_ROW_COUNT];
    let mut inputs = [HWND::default(); HOTKEY_ROW_COUNT];

    for (idx, row) in HOTKEY_ROWS.iter().enumerate() {
        let label_w = to_wide_null(row.label);
        labels[idx] = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(label_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                100,
                20,
                hwnd,
                None,
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        apply_font(labels[idx], body_font);

        inputs[idx] = unsafe {
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                PCWSTR::null(),
                recorder_style,
                0,
                0,
                120,
                26,
                hwnd,
                HMENU((IDC_INPUT_BASE + idx) as *mut c_void),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        apply_font(inputs[idx], body_font);
        set_window_text_utf8(inputs[idx], &initial_values[idx]);
        subclass_child(
            inputs[idx],
            &ORIG_RECORDER_WNDPROC,
            Some(recorder_subclass_proc),
        );
    }

    let hint_label = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("点击任意输入框后直接按下组合键即可录制；Backspace 恢复该项默认"),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            100,
            20,
            hwnd,
            None,
            hinstance,
            None,
        )
        .unwrap_or_default()
    };
    apply_font(hint_label, hint_font);

    let btn_specs = [
        (
            IDC_BTN_RESET_ALL,
            w!("恢复全部默认"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
        ),
        (
            IDC_BTN_SAVE,
            w!("保存并生效"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
        ),
        (
            IDC_BTN_CANCEL,
            w!("取消"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
        ),
    ];

    let mut buttons = [HWND::default(); 3];
    for (idx, &(id, text, style)) in btn_specs.iter().enumerate() {
        buttons[idx] = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                style,
                0,
                0,
                90,
                30,
                hwnd,
                HMENU(id as *mut c_void),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        apply_font(buttons[idx], body_font);
        subclass_child(
            buttons[idx],
            &ORIG_BUTTON_WNDPROC,
            Some(button_subclass_proc),
        );
    }

    let children = ChildHandles {
        global_header,
        feature_header,
        labels,
        inputs,
        hint_label,
        buttons,
    };

    // Attach heap state only after CreateWindowExW has succeeded so WM_NCDESTROY is sole owner.
    let state = Box::new(RefCell::new(HotkeyWindowState {
        owner_hwnd,
        children,
        focused_input: HWND::default(),
        body_font,
        section_font,
        hint_font,
    }));
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        theme::apply(hwnd);
    }

    layout_controls(hwnd, children);

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn hotkey_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<HotkeyWindowState>;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_NCDESTROY {
        let _ = ACTIVE_WINDOW_HWND.compare_exchange(
            hwnd.0 as usize,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr as *mut RefCell<HotkeyWindowState>));
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let cell = &*state_ptr;

    match msg {
        WM_SIZE => {
            let children = cell.try_borrow().ok().map(|st| st.children);
            if let Some(ch) = children {
                layout_controls(hwnd, ch);
            }
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_DRAWITEM => LRESULT(
            super::settings::paint::action(hwnd, lparam, IDC_BTN_SAVE as i32),
        ),
        theme::CHANGED => {
            theme::apply(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            theme::fit(hwnd, *(lparam.0 as *const RECT));
            let client = theme::bounds(hwnd);
            let dpi = fitted_dpi(client.right, client.bottom, (wparam.0 & 0xffff) as u32);
            let body = create_ui_font(dpi, 14, FW_NORMAL.0 as i32);
            let heading = create_ui_font(dpi, 14, FW_SEMIBOLD.0 as i32);
            let hint = create_ui_font(dpi, 12, FW_NORMAL.0 as i32);
            let (ch, old) = {
                let Ok(mut st) = cell.try_borrow_mut() else {
                    return LRESULT(0);
                };
                (
                    st.children,
                    [
                        std::mem::replace(&mut st.body_font, body),
                        std::mem::replace(&mut st.section_font, heading),
                        std::mem::replace(&mut st.hint_font, hint),
                    ],
                )
            };
            for child in ch.inputs.iter().chain(&ch.labels).chain(&ch.buttons) {
                apply_font(*child, body);
            }
            apply_font(ch.global_header, heading);
            apply_font(ch.feature_header, heading);
            apply_font(ch.hint_label, hint);
            for font in old {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
            layout_controls(hwnd, ch);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            theme::minimum(hwnd, lparam, BASE_WIDTH, BASE_HEIGHT);
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            let dc = HDC(wparam.0 as _);
            FillRect(
                dc,
                &theme::bounds(hwnd),
                theme::brush(dc, theme::BG, theme::INK),
            );
            LRESULT(1)
        }
        WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as _);
            let ctrl = HWND(lparam.0 as _);
            let Ok(st) = cell.try_borrow() else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            };
            let ch = &st.children;
            let (bg, ink) = if ch.inputs.contains(&ctrl) {
                (
                    if st.focused_input == ctrl {
                        theme::SELECTED
                    } else {
                        theme::SURFACE
                    },
                    theme::INK,
                )
            } else if ctrl == ch.global_header || ctrl == ch.feature_header {
                (theme::BG, theme::LINK)
            } else if ctrl == ch.hint_label {
                (theme::BG, theme::MUTED)
            } else {
                (theme::BG, theme::INK)
            };
            LRESULT(theme::brush(dc, bg, ink).0 as isize)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let ctrl_id = wparam.0 & 0xFFFF;
            let notify_code = (wparam.0 >> 16) & 0xFFFF;
            if notify_code != BN_CLICKED_CODE {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            match ctrl_id {
                IDC_BTN_RESET_ALL => {
                    let inputs = cell.try_borrow().ok().map(|st| st.children.inputs);
                    // Borrow dropped before SetWindowTextW dispatches WM_CTLCOLORSTATIC.
                    if let Some(inputs) = inputs {
                        let defaults = extract_form_values(&AppConfig::default());
                        for (input_hwnd, val) in inputs.iter().zip(defaults.iter()) {
                            set_window_text_utf8(*input_hwnd, val);
                        }
                    }
                    LRESULT(0)
                }
                IDC_BTN_SAVE => {
                    let snapshot = cell
                        .try_borrow()
                        .ok()
                        .map(|st| (st.owner_hwnd, st.children.inputs));
                    // Borrow dropped before reading/MessageBoxW/PostMessageW/DestroyWindow.
                    if let Some((owner, inputs)) = snapshot {
                        let form_values: [String; HOTKEY_ROW_COUNT] =
                            std::array::from_fn(|i| get_window_text_utf8(inputs[i]));
                        match AppConfig::load()
                            .and_then(|cfg| apply_and_validate_form(&cfg, &form_values))
                        {
                            Ok(updated) => {
                                if let Err(err) = crate::save_hotkeys(owner, updated) {
                                    show_warning_box(hwnd, &err);
                                    return LRESULT(0);
                                }
                                crate::platform::tray::show_balloon_tip(
                                    owner,
                                    "AureSnap",
                                    "快捷键已保存并生效",
                                );
                                let _ = DestroyWindow(hwnd);
                            }
                            Err(msg) => {
                                show_warning_box(hwnd, &msg);
                            }
                        }
                    }
                    LRESULT(0)
                }
                IDC_BTN_CANCEL => {
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_DESTROY => {
            let _ = ACTIVE_WINDOW_HWND.compare_exchange(
                hwnd.0 as usize,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_form_values_matches_default_config_in_order() {
        let cfg = AppConfig::default();
        let vals = extract_form_values(&cfg);
        assert_eq!(
            vals,
            [
                "F1", "F2", "F3", "O", "T", "L", "C", "Ctrl+C", "Ctrl+S", "Ctrl+T", "Ctrl+Z",
                "Ctrl+Y"
            ]
        );
    }

    #[test]
    fn apply_and_validate_form_updates_all_fields_and_preserves_other_settings() {
        let base = AppConfig {
            jpeg_quality: 80,
            ocr_language: "en".to_string(),
            auto_check_updates: false,
            ..Default::default()
        };
        let form = [
            "Ctrl+Alt+1".to_string(),
            "Ctrl+Alt+2".to_string(),
            "Ctrl+Alt+3".to_string(),
            "ctrl+o".to_string(),
            "Alt+T".to_string(),
            "Shift+L".to_string(),
            "Alt+C".to_string(),
            "Ctrl+Shift+C".to_string(),
            "Ctrl+Shift+S".to_string(),
            "Ctrl+Shift+P".to_string(),
            "Alt+Z".to_string(),
            "Alt+Y".to_string(),
        ];

        let updated = apply_and_validate_form(&base, &form).expect("valid form");
        assert_eq!(updated.capture_hotkey, "Ctrl+Alt+1");
        assert_eq!(updated.scroll_hotkey, "Ctrl+Alt+2");
        assert_eq!(updated.pin_hotkey, "Ctrl+Alt+3");
        assert_eq!(updated.ocr_hotkey, "Ctrl+O");
        assert_eq!(updated.translate_hotkey, "Alt+T");
        assert_eq!(updated.overlay_scroll_hotkey, "Shift+L");
        assert_eq!(updated.copy_color_hotkey, "Alt+C");
        assert_eq!(updated.overlay_copy_hotkey, "Ctrl+Shift+C");
        assert_eq!(updated.overlay_save_hotkey, "Ctrl+Shift+S");
        assert_eq!(updated.overlay_pin_hotkey, "Ctrl+Shift+P");
        assert_eq!(updated.undo_hotkey, "Alt+Z");
        assert_eq!(updated.redo_hotkey, "Alt+Y");

        // Non-hotkey config settings must remain untouched.
        assert_eq!(updated.jpeg_quality, 80);
        assert_eq!(updated.ocr_language, "en");
        assert!(!updated.auto_check_updates);
    }

    #[test]
    fn apply_and_validate_form_rejects_invalid_and_conflicting_hotkeys() {
        let base = AppConfig::default();

        // Invalid hotkey
        let mut invalid_form = extract_form_values(&base);
        invalid_form[3] = "NotAKey".to_string();
        let err = apply_and_validate_form(&base, &invalid_form).unwrap_err();
        assert!(err.contains("OCR 文字识别"), "unexpected error: {err}");

        // Global conflict
        let mut global_conflict = extract_form_values(&base);
        global_conflict[1] = "f1".to_string();
        let err = apply_and_validate_form(&base, &global_conflict).unwrap_err();
        assert!(err.contains("极速截图") && err.contains("滚动长截图"), "unexpected error: {err}");

        // Feature conflict
        let mut feature_conflict = extract_form_values(&base);
        feature_conflict[3] = "Ctrl+S".to_string();
        let err = apply_and_validate_form(&base, &feature_conflict).unwrap_err();
        assert!(err.contains("OCR 文字识别") && err.contains("保存截图"), "unexpected error: {err}");
    }

    #[test]
    fn compute_layout_produces_non_overlapping_rows_and_buttons() {
        for &(w, h, dpi) in &[
            (484, 557, 96),
            (720, 820, 144),
            (720, 648, 144),
            (968, 924, 192),
            (1200, 924, 240),
            (968, 572, 192),
        ] {
            let layout = compute_layout(w, h, dpi);
            assert!(layout.global_header.y + layout.global_header.h <= layout.inputs[0].y);
            for i in 0..GLOBAL_ROW_COUNT - 1 {
                assert!(layout.inputs[i].y + layout.inputs[i].h <= layout.inputs[i + 1].y);
            }
            assert!(
                layout.inputs[GLOBAL_ROW_COUNT - 1].y + layout.inputs[GLOBAL_ROW_COUNT - 1].h
                    <= layout.feature_header.y
            );
            assert!(
                layout.feature_header.y + layout.feature_header.h
                    <= layout.inputs[GLOBAL_ROW_COUNT].y
            );
            for i in GLOBAL_ROW_COUNT..HOTKEY_ROW_COUNT - 1 {
                assert!(layout.inputs[i].y + layout.inputs[i].h <= layout.inputs[i + 1].y);
            }
            assert!(
                layout.inputs[HOTKEY_ROW_COUNT - 1].y + layout.inputs[HOTKEY_ROW_COUNT - 1].h
                    <= layout.hint_label.y
            );
            assert!(layout.hint_label.y + layout.hint_label.h <= layout.buttons[0].y);
            for pair in layout.buttons.windows(2) {
                assert!(pair[0].x + pair[0].w <= pair[1].x);
            }
            for i in 0..HOTKEY_ROW_COUNT {
                assert!(layout.labels[i].x + layout.labels[i].w <= layout.inputs[i].x);
                assert!(layout.inputs[i].x + layout.inputs[i].w <= w);
            }
            assert!(layout.buttons[2].x + layout.buttons[2].w <= w);
            assert!(layout.buttons[2].y + layout.buttons[2].h <= h);
        }
    }
}
