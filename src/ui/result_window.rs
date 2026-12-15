//! Modern native bilingual Win32 popup window for displaying, editing, copying, translating,
//! and pinning OCR results.

use super::theme;
use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, FillRect, GetMonitorInfoW, MonitorFromPoint, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD,
    HBRUSH, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_CTLCOLORBTN, WM_CTLCOLORLISTBOX, WM_DPICHANGED,
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos,
    GetParent, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsWindow, LoadCursorW,
    MoveWindow, PostMessageW, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, BS_OWNERDRAW, CS_HREDRAW, CS_VREDRAW,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GWLP_USERDATA, GWLP_WNDPROC, HMENU, IDC_ARROW,
    SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_NCDESTROY, WM_SETFONT, WM_SIZE, WNDCLASSEXW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::AppConfig;
use crate::platform::clipboard;
use crate::translate::{self, TranslationResult};

/// Custom window message posted to the main controller window when the user clicks "贴图到桌面".
pub const WM_PIN_TEXT_REQUEST: u32 = 0x8000 + 301;

/// Internal message posted from background translation threads to the result window.
const WM_AI_OCR_DONE: u32 = WM_APP + 102;
const WM_APP_TRANSLATE_DONE: u32 = WM_APP + 101;

const RESULT_WINDOW_CLASS: PCWSTR = w!("HgJietuOcrResultWindow");

const IDC_OCR_EDIT: usize = 101;
const IDC_TRANS_EDIT: usize = 102;
const IDC_BTN_COPY_OCR: usize = 201;
const IDC_BTN_COPY_TRANS: usize = 202;
const IDC_BTN_TRANSLATE: usize = 203;
const IDC_BTN_PIN: usize = 204;
const IDC_BTN_CLOSE: usize = 205;
const IDC_COMBO_ENGINE: usize = 301;
const IDC_COMBO_LANG: usize = 302;

const EM_SETSEL: u32 = 0x00B1;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const BN_CLICKED_CODE: usize = 0;
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CBN_SELCHANGE_CODE: usize = 1;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_SETCURSEL: u32 = 0x014E;
const TRANSLATING_PLACEHOLDER: &str = "正在翻译...";

/// Base logical window dimensions at 96 DPI.
const BASE_WIDTH: i32 = 560;
const BASE_HEIGHT: i32 = 510;
const MIN_WIDTH: i32 = 460;
const MIN_HEIGHT: i32 = 390;

/// Global handoff slot for text waiting to be pinned to the desktop by the controller window.
static PENDING_PIN_TEXT: Mutex<Option<String>> = Mutex::new(None);
static REGISTER_CLASS_ONCE: Once = Once::new();
static ORIG_EDIT_WNDPROC: AtomicUsize = AtomicUsize::new(0);
static ORIG_BUTTON_WNDPROC: AtomicUsize = AtomicUsize::new(0);

type PendingTranslation = Arc<Mutex<Option<(u64, Result<TranslationResult, String>)>>>;

/// Takes and clears the pending text queued by clicking "贴图到桌面" in an OCR result window.
pub fn take_pending_pin_text() -> Option<String> {
    PENDING_PIN_TEXT
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
}

fn store_pending_pin_text(text: String) {
    if let Ok(mut guard) = PENDING_PIN_TEXT.lock() {
        *guard = Some(text);
    }
}

/// Pure rectangle helper used to compute and test responsive window layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ControlRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowLayout {
    pub engine_label: ControlRect,
    pub engine_combo: ControlRect,
    pub lang_label: ControlRect,
    pub lang_combo: ControlRect,
    pub combo_drop_h: i32,
    pub ocr_label: ControlRect,
    pub ocr_edit: ControlRect,
    pub trans_label: ControlRect,
    pub trans_edit: ControlRect,
    pub buttons: [ControlRect; 5],
}

pub(crate) fn compute_layout(client_w: i32, client_h: i32, dpi: u32) -> WindowLayout {
    let scale = |px: i32| ((px as i64 * dpi.max(96) as i64 + 48) / 96) as i32;

    let cw = client_w.max(scale(320));
    let ch = client_h.max(scale(300));
    let pad = scale(14);
    let bar_h = scale(26);
    let combo_drop_h = scale(220);
    let label_h = scale(20);
    let label_gap = scale(4);
    let section_gap = scale(10);
    let btn_h = scale(32);
    let btn_gap = scale(8);
    let content_w = (cw - pad * 2).max(120);

    // Top control bar: "翻译源:" [Combo]   "目标语言:" [Combo]
    let bar_gap = scale(6);
    let group_gap = scale(14);
    let engine_label_w = scale(52);
    let lang_label_w = scale(68);
    let combo_avail = (content_w - engine_label_w - lang_label_w - bar_gap * 2 - group_gap).max(100);
    let engine_combo_w = (combo_avail * 55 / 100).max(50);
    let lang_combo_w = (combo_avail - engine_combo_w).max(50);

    let y_bar = pad;
    let y_bar_label = y_bar + scale(3);
    let x_engine_label = pad;
    let x_engine_combo = x_engine_label + engine_label_w + bar_gap;
    let x_lang_label = x_engine_combo + engine_combo_w + group_gap;
    let x_lang_combo = x_lang_label + lang_label_w + bar_gap;

    let fixed_h = pad * 2 + bar_h + label_h * 2 + label_gap * 2 + section_gap * 3 + btn_h;
    let edits_total_h = (ch - fixed_h).max(scale(100));
    let ocr_edit_h = (edits_total_h * 46 / 100).max(scale(48));
    let trans_edit_h = (edits_total_h - ocr_edit_h).max(scale(48));

    let y_ocr_label = y_bar + bar_h + section_gap;
    let y_ocr_edit = y_ocr_label + label_h + label_gap;
    let y_trans_label = y_ocr_edit + ocr_edit_h + section_gap;
    let y_trans_edit = y_trans_label + label_h + label_gap;
    let y_btns = y_trans_edit + trans_edit_h + section_gap;

    // 5 buttons with slightly wider "翻译 / 切换中英" button (weights: 18, 18, 28, 22, 14).
    let weights = [18i32, 18, 28, 22, 14];
    let total_weight: i32 = weights.iter().sum();
    let total_btn_w = (content_w - btn_gap * 4).max(50);

    let mut buttons = [ControlRect {
        x: 0,
        y: y_btns,
        w: 0,
        h: btn_h,
    }; 5];
    let mut cursor_x = pad;
    for i in 0..5 {
        let w = if i == 4 {
            (pad + content_w - cursor_x).max(20)
        } else {
            (total_btn_w * weights[i] / total_weight).max(20)
        };
        buttons[i] = ControlRect {
            x: cursor_x,
            y: y_btns,
            w,
            h: btn_h,
        };
        cursor_x += w + btn_gap;
    }

    WindowLayout {
        engine_label: ControlRect {
            x: x_engine_label,
            y: y_bar_label,
            w: engine_label_w,
            h: label_h,
        },
        engine_combo: ControlRect {
            x: x_engine_combo,
            y: y_bar,
            w: engine_combo_w,
            h: bar_h,
        },
        lang_label: ControlRect {
            x: x_lang_label,
            y: y_bar_label,
            w: lang_label_w,
            h: label_h,
        },
        lang_combo: ControlRect {
            x: x_lang_combo,
            y: y_bar,
            w: lang_combo_w,
            h: bar_h,
        },
        combo_drop_h,
        ocr_label: ControlRect {
            x: pad,
            y: y_ocr_label,
            w: content_w,
            h: label_h,
        },
        ocr_edit: ControlRect {
            x: pad,
            y: y_ocr_edit,
            w: content_w,
            h: ocr_edit_h,
        },
        trans_label: ControlRect {
            x: pad,
            y: y_trans_label,
            w: content_w,
            h: label_h,
        },
        trans_edit: ControlRect {
            x: pad,
            y: y_trans_edit,
            w: content_w,
            h: trans_edit_h,
        },
        buttons,
    }
}

/// Converts LF/CR line endings to CRLF as required by Win32 multiline `EDIT` controls.
pub(crate) fn to_crlf(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized.replace('\n', "\r\n")
}

/// Normalizes CRLF/CR line endings read back from a Win32 `EDIT` control into LF.
pub(crate) fn from_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Picks the next target language when the user clicks "翻译 / 切换中英".
///
/// - If the OCR text was edited since the last translation, auto-detects fresh from `source_text`.
/// - If the previous translation of the same text failed, retries the same target language.
/// - Other languages stay selected. Chinese and English toggle between `"zh-CN"` and `"en"`.
pub(crate) fn next_toggle_target(
    last_target: Option<&str>,
    last_source: Option<&str>,
    last_failed: bool,
    source_text: &str,
    configured_target: &str,
) -> &'static str {
    let trimmed = source_text.trim();
    let source_changed = last_source.map(str::trim) != Some(trimmed);
    if source_changed {
        return translate::detect_target_lang(trimmed, configured_target);
    }

    match last_target {
        None => translate::detect_target_lang(trimmed, configured_target),
        Some(prev) if last_failed || !matches!(prev, "en" | "zh-CN") => {
            translate::detect_target_lang(trimmed, prev)
        }
        Some(prev) if prev.eq_ignore_ascii_case("en") => "zh-CN",
        Some(_) => "en",
    }
}

/// Chooses the text to pin to the desktop: prefers valid non-empty translation, otherwise OCR text.
pub(crate) fn select_pin_text(ocr_text: &str, trans_text: &str, has_trans_error: bool) -> Option<String> {
    let trans_trimmed = trans_text.trim();
    if !has_trans_error && !trans_trimmed.is_empty() && trans_trimmed != TRANSLATING_PLACEHOLDER {
        return Some(trans_trimmed.to_string());
    }
    let ocr_trimmed = ocr_text.trim();
    if !ocr_trimmed.is_empty() {
        return Some(ocr_trimmed.to_string());
    }
    None
}

struct ResultWindowState {
    owner_hwnd: HWND,
    config: AppConfig,
    engine_label: HWND,
    engine_combo: HWND,
    lang_label: HWND,
    lang_combo: HWND,
    ocr_label: HWND,
    ocr_edit: HWND,
    trans_label: HWND,
    trans_edit: HWND,
    buttons: [HWND; 5],
    body_font: HFONT,
    label_font: HFONT,
    latest_request_id: Arc<AtomicU64>,
    last_target_lang: Option<String>,
    last_translated_source: Option<String>,
    last_translation_failed: bool,
    cancelled: Arc<AtomicBool>,
    pending_result: PendingTranslation,
    ai_request: Option<(std::sync::mpsc::Receiver<Result<String, String>>, bool)>,
}

/// Stores a translation result into `pending` only if `req_id` is still the latest active request
/// and is not older than any unconsumed result already stored. Returns `true` when the caller
/// should post `WM_APP_TRANSLATE_DONE`.
fn store_translation_if_latest(
    pending: &PendingTranslation,
    latest_request_id: &AtomicU64,
    cancelled: &AtomicBool,
    req_id: u64,
    result: Result<TranslationResult, String>,
) -> bool {
    if cancelled.load(Ordering::Acquire) || latest_request_id.load(Ordering::Acquire) != req_id {
        return false;
    }
    let Ok(mut guard) = pending.lock() else {
        return false;
    };
    if cancelled.load(Ordering::Acquire) || latest_request_id.load(Ordering::Acquire) != req_id {
        return false;
    }
    if guard.as_ref().is_some_and(|(prev, _)| req_id < *prev) {
        return false;
    }
    *guard = Some((req_id, result));
    true
}

impl Drop for ResultWindowState {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        unsafe {
            if !self.body_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.body_font.0));
            }
            if !self.label_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.label_font.0));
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
        from_crlf(&String::from_utf16_lossy(&buf[..copied as usize]))
    }
}

fn create_ui_font(dpi: u32, height_96: i32, weight: i32) -> HFONT {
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

#[derive(Clone, Copy)]
struct ChildHandles {
    engine_label: HWND,
    engine_combo: HWND,
    lang_label: HWND,
    lang_combo: HWND,
    ocr_label: HWND,
    ocr_edit: HWND,
    trans_label: HWND,
    trans_edit: HWND,
    buttons: [HWND; 5],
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

    move_control(children.engine_label, layout.engine_label);
    move_control(
        children.engine_combo,
        ControlRect {
            h: layout.combo_drop_h,
            ..layout.engine_combo
        },
    );
    move_control(children.lang_label, layout.lang_label);
    move_control(
        children.lang_combo,
        ControlRect {
            h: layout.combo_drop_h,
            ..layout.lang_combo
        },
    );
    move_control(children.ocr_label, layout.ocr_label);
    move_control(children.ocr_edit, layout.ocr_edit);
    move_control(children.trans_label, layout.trans_label);
    move_control(children.trans_edit, layout.trans_edit);
    for (btn, rect) in children.buttons.iter().zip(layout.buttons.iter()) {
        move_control(*btn, *rect);
    }
}

pub(crate) fn find_option_index(options: &[(&str, &str)], id: &str) -> usize {
    let needle = id.trim();
    options
        .iter()
        .position(|(opt_id, _)| opt_id.eq_ignore_ascii_case(needle))
        .unwrap_or(0)
}

fn populate_combobox(combo: HWND, options: &[(&str, &str)], selected_id: &str) {
    if combo.is_invalid() {
        return;
    }
    for &(_, label) in options {
        let wide = to_wide_null(label);
        unsafe {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
    }
    let idx = find_option_index(options, selected_id);
    unsafe {
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    }
}

fn select_combobox_by_id(combo: HWND, options: &[(&str, &str)], id: &str) {
    if combo.is_invalid() {
        return;
    }
    let idx = find_option_index(options, id);
    unsafe {
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    }
}

fn get_selected_option_id(combo: HWND, options: &[(&'static str, &str)]) -> &'static str {
    if combo.is_invalid() || options.is_empty() {
        return options.first().map_or("auto", |(id, _)| *id);
    }
    let idx = unsafe { SendMessageW(combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
    if idx >= 0 && (idx as usize) < options.len() {
        options[idx as usize].0
    } else {
        options[0].0
    }
}

pub(crate) fn engine_display_name(engine: &str) -> &str {
    match engine.trim() {
        "Google" => "Google 翻译",
        "MyMemory" => "MyMemory 翻译",
        "Youdao" | "有道翻译" => "有道翻译",
        "DeepL" => "DeepL API",
        "OpenAI-Compatible" => "OpenAI 兼容",
        "Lingva" => "Lingva 翻译",
        other => other,
    }
}

fn target_display_name(target_lang: &str) -> &'static str {
    match target_lang {
        "en" => "英文",
        "ja" => "日文",
        "ko" => "韩文",
        _ => translate::TARGET_LANGUAGES
            .iter()
            .find(|(id, _)| *id == target_lang)
            .map_or("中文", |(_, label)| *label),
    }
}

fn enable_copy_translation(hwnd: HWND, enabled: bool) {
    unsafe {
        if let Ok(button) =
            windows::Win32::UI::WindowsAndMessaging::GetDlgItem(hwnd, IDC_BTN_COPY_TRANS as i32)
        {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(button, enabled);
        }
    }
}

fn start_translation(
    hwnd: HWND,
    cell: &RefCell<ResultWindowState>,
    engine_override: Option<&str>,
    target_lang: &str,
) {
    let Ok((ocr_edit, trans_label, trans_edit)) = cell
        .try_borrow()
        .map(|st| (st.ocr_edit, st.trans_label, st.trans_edit))
    else {
        return;
    };

    enable_copy_translation(hwnd, false);
    let source_text = get_window_text_utf8(ocr_edit);
    let source_trimmed = source_text.trim();
    if source_trimmed.is_empty() {
        if let Ok(mut st) = cell.try_borrow_mut() {
            // Invalidate any in-flight background translation so it cannot overwrite the empty notice.
            st.latest_request_id.fetch_add(1, Ordering::AcqRel);
            st.last_translated_source = None;
            st.last_translation_failed = true;
        }
        set_window_text_utf8(trans_label, "翻译结果（原文为空）");
        set_window_text_utf8(trans_edit, "");
        return;
    }

    let resolved_target = translate::detect_target_lang(source_trimmed, target_lang);

    let (req_id, cancelled, pending, latest_req) = {
        let Ok(mut st) = cell.try_borrow_mut() else {
            return;
        };
        let req_id = st.latest_request_id.fetch_add(1, Ordering::AcqRel) + 1;
        st.last_target_lang = Some(resolved_target.to_string());
        st.last_translated_source = Some(source_trimmed.to_string());
        st.last_translation_failed = false;
        (
            req_id,
            Arc::clone(&st.cancelled),
            Arc::clone(&st.pending_result),
            Arc::clone(&st.latest_request_id),
        )
    };

    // No RefCell borrow is held while updating child controls (SetWindowTextW on STATIC
    // synchronously dispatches WM_CTLCOLORSTATIC back into result_wnd_proc).
    set_window_text_utf8(
        trans_label,
        &format!(
            "翻译结果（正在翻译为{}...）",
            target_display_name(resolved_target)
        ),
    );
    set_window_text_utf8(trans_edit, TRANSLATING_PLACEHOLDER);

    let engine_opt = engine_override.map(str::to_string);
    let target = resolved_target.to_string();
    let hwnd_raw = hwnd.0 as usize;

    thread::spawn(move || {
        let result = AppConfig::load().and_then(|cfg| {
            if engine_opt
                .as_deref()
                .is_some_and(|id| id != cfg.translate_engine)
            {
                return Err("翻译服务已更改，请重新选择服务或打开新的结果窗口".into());
            }
            translate::translate_text_with_engine(&source_text, &cfg, None, Some(&target))
        });
        if !store_translation_if_latest(&pending, &latest_req, &cancelled, req_id, result) {
            return;
        }
        let target_hwnd = HWND(hwnd_raw as *mut c_void);
        if !cancelled.load(Ordering::Acquire)
            && latest_req.load(Ordering::Acquire) == req_id
            && unsafe { IsWindow(target_hwnd).as_bool() }
        {
            unsafe {
                let _ = PostMessageW(
                    target_hwnd,
                    WM_APP_TRANSLATE_DONE,
                    WPARAM(req_id as usize),
                    LPARAM(0),
                );
            }
        }
    });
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

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN {
        let vk = wparam.0 as u16;
        if vk == VK_ESCAPE.0 {
            if let Ok(parent) = GetParent(hwnd) {
                if !parent.is_invalid() {
                    let _ = PostMessageW(parent, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            return LRESULT(0);
        }
        if vk == b'A' as u16 && (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
            let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));
            return LRESULT(0);
        }
    } else if msg == WM_CHAR && wparam.0 == 0x01 {
        // Swallow Ctrl+A control character (SOH) so the multiline EDIT control does not beep.
        return LRESULT(0);
    }
    let orig = ORIG_EDIT_WNDPROC.load(Ordering::Acquire);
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
    let orig = ORIG_BUTTON_WNDPROC.load(Ordering::Acquire);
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
            lpfnWndProc: Some(result_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszClassName: RESULT_WINDOW_CLASS,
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

/// Opens a modeless native Win32 OCR & Translation popup window centered on the active monitor.
///
/// When `auto_translate` is `true`, translation begins automatically on a background thread and
/// updates the translation pane safely once complete.
pub fn show_ocr_result_window(owner: HWND, text: String, translate: bool, cfg: AppConfig) {
    show_result(owner, text, None, translate, cfg);
}

pub fn recognize_selection(
    owner: HWND,
    image: crate::types::CapturedImage,
    translate: bool,
    cfg: AppConfig,
) {
    if cfg.ai_ocr {
        show_result(owner, String::new(), Some(image), translate, cfg);
    } else {
        let result = crate::ocr::recognize_image(&image, &cfg.ocr_language);
        match crate::ocr::recognized_text(result) {
            Ok(text) => show_ocr_result_window(owner, text, translate, cfg),
            Err(message) => crate::platform::tray::show_balloon_tip(owner, "文字识别", &message),
        }
    }
}

fn show_result(
    owner_hwnd: HWND,
    ocr_text: String,
    image: Option<crate::types::CapturedImage>,
    auto_translate: bool,
    mut config: AppConfig,
) -> HWND {
    // Existing pins retain a snapshot taken before the engine may have changed.
    if !owner_hwnd.is_invalid() {
        let index = unsafe { SendMessageW(owner_hwnd, crate::WM_GET_ENGINE, WPARAM(0), LPARAM(0)) };
        if index.0 > 0 {
            if let Some((id, _)) = translate::TRANSLATE_ENGINES.get(index.0 as usize - 1) {
                config.translate_engine = id.to_string();
            }
        }
    }
    ensure_window_class_registered();

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    let (init_x, init_y) = centered_window_origin(BASE_WIDTH, BASE_HEIGHT);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            RESULT_WINDOW_CLASS,
            w!("AureSnap — OCR 与翻译"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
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
        _ => return HWND::default(),
    };

    // Scale initial window size for the monitor's DPI and re-center cleanly.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    if dpi != 96 {
        let scaled_w = (BASE_WIDTH as i64 * dpi as i64 / 96) as i32;
        let scaled_h = (BASE_HEIGHT as i64 * dpi as i64 / 96) as i32;
        let (cx, cy) = centered_window_origin(scaled_w, scaled_h);
        unsafe {
            let _ = MoveWindow(hwnd, cx, cy, scaled_w, scaled_h, false);
        }
    }

    let body_font = create_ui_font(dpi, 15, FW_NORMAL.0 as i32);
    let label_font = create_ui_font(dpi, 14, FW_SEMIBOLD.0 as i32);

    let engine_label = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("翻译源:"),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            60,
            20,
            hwnd,
            None,
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    let combo_style = WINDOW_STYLE(
        WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST,
    );

    let engine_combo = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("COMBOBOX"),
            PCWSTR::null(),
            combo_style,
            0,
            0,
            140,
            220,
            hwnd,
            HMENU(IDC_COMBO_ENGINE as *mut c_void),
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    let lang_label = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("目标语言:"),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            70,
            20,
            hwnd,
            None,
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    let lang_combo = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("COMBOBOX"),
            PCWSTR::null(),
            combo_style,
            0,
            0,
            120,
            220,
            hwnd,
            HMENU(IDC_COMBO_LANG as *mut c_void),
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    let ocr_label = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("识别原文 (OCR)"),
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

    let edit_style = WINDOW_STYLE(
        WS_CHILD.0
            | WS_VISIBLE.0
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | ES_MULTILINE as u32
            | ES_AUTOVSCROLL as u32
            | ES_WANTRETURN as u32,
    );

    let ocr_edit = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            PCWSTR::null(),
            edit_style,
            0,
            0,
            100,
            100,
            hwnd,
            HMENU(IDC_OCR_EDIT as *mut c_void),
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    let trans_label = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("翻译结果"),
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

    let trans_edit = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            PCWSTR::null(),
            edit_style,
            0,
            0,
            100,
            100,
            hwnd,
            HMENU(IDC_TRANS_EDIT as *mut c_void),
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    let btn_specs = [
        (IDC_BTN_COPY_OCR, w!("复制原文")),
        (IDC_BTN_COPY_TRANS, w!("复制译文")),
        (IDC_BTN_TRANSLATE, w!("翻译 / 切换中英")),
        (IDC_BTN_PIN, w!("贴图到桌面")),
        (IDC_BTN_CLOSE, w!("关闭")),
    ];
    let btn_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32);
    let mut buttons = [HWND::default(); 5];
    for (idx, &(id, label)) in btn_specs.iter().enumerate() {
        buttons[idx] = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                label,
                btn_style,
                0,
                0,
                80,
                30,
                hwnd,
                HMENU(id as *mut c_void),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        apply_font(buttons[idx], body_font);
        subclass_child(buttons[idx], &ORIG_BUTTON_WNDPROC, Some(button_subclass_proc));
    }

    apply_font(engine_label, label_font);
    apply_font(engine_combo, body_font);
    apply_font(lang_label, label_font);
    apply_font(lang_combo, body_font);
    apply_font(ocr_label, label_font);
    apply_font(trans_label, label_font);
    apply_font(ocr_edit, body_font);
    apply_font(trans_edit, body_font);

    populate_combobox(
        engine_combo,
        translate::TRANSLATE_ENGINES,
        &config.translate_engine,
    );
    populate_combobox(
        lang_combo,
        translate::TARGET_LANGUAGES,
        &config.translate_target_lang,
    );

    subclass_child(ocr_edit, &ORIG_EDIT_WNDPROC, Some(edit_subclass_proc));
    subclass_child(trans_edit, &ORIG_EDIT_WNDPROC, Some(edit_subclass_proc));

    // Raise default 30KB Win32 multiline EDIT text limit so large OCR captures never truncate.
    unsafe {
        if !ocr_edit.is_invalid() {
            let _ = SendMessageW(ocr_edit, EM_SETLIMITTEXT, WPARAM(0), LPARAM(0));
        }
        if !trans_edit.is_invalid() {
            let _ = SendMessageW(trans_edit, EM_SETLIMITTEXT, WPARAM(0), LPARAM(0));
        }
    }

    set_window_text_utf8(ocr_edit, &to_crlf(&ocr_text));

    // Attach heap state only after CreateWindowExW has succeeded so WM_NCDESTROY is the sole owner.
    let state = Box::new(RefCell::new(ResultWindowState {
        owner_hwnd,
        config: config.clone(),
        engine_label,
        engine_combo,
        lang_label,
        lang_combo,
        ocr_label,
        ocr_edit,
        trans_label,
        trans_edit,
        buttons,
        body_font,
        label_font,
        latest_request_id: Arc::new(AtomicU64::new(0)),
        last_target_lang: None,
        last_translated_source: None,
        last_translation_failed: false,
        cancelled: Arc::new(AtomicBool::new(false)),
        pending_result: Arc::new(Mutex::new(None)),
        ai_request: None,
    }));
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        theme::initialize(hwnd);
    }

    let children = ChildHandles {
        engine_label,
        engine_combo,
        lang_label,
        lang_combo,
        ocr_label,
        ocr_edit,
        trans_label,
        trans_edit,
        buttons,
    };
    layout_controls(hwnd, children);

    enable_copy_translation(hwnd, false);
    if let Some(image) = image {
        set_window_text_utf8(ocr_label, "正在使用 AI 识别文字…");
        let (tx, rx) = std::sync::mpsc::channel();
        unsafe {
            (*state_ptr).borrow_mut().ai_request = Some((rx, auto_translate));
            for control in [ocr_edit, engine_combo, lang_combo] {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(control, false);
            }
        }
        let target = hwnd.0 as usize;
        std::thread::spawn(move || {
            let result = translate::recognize_with_ai(&image, &config);
            if tx.send(result).is_ok() {
                unsafe {
                    let _ = PostMessageW(HWND(target as _), WM_AI_OCR_DONE, WPARAM(0), LPARAM(0));
                }
            }
        });
    } else if auto_translate && !ocr_text.trim().is_empty() {
        let cell = unsafe { &*state_ptr };
        start_translation(
            hwnd,
            cell,
            Some(&config.translate_engine),
            &config.translate_target_lang,
        );
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    hwnd
}

unsafe extern "system" fn result_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ResultWindowState>;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr as *mut RefCell<ResultWindowState>));
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let cell = &*state_ptr;

    match msg {
        WM_SIZE => {
            let children = cell.try_borrow().ok().map(|st| ChildHandles {
                engine_label: st.engine_label,
                engine_combo: st.engine_combo,
                lang_label: st.lang_label,
                lang_combo: st.lang_combo,
                ocr_label: st.ocr_label,
                ocr_edit: st.ocr_edit,
                trans_label: st.trans_label,
                trans_edit: st.trans_edit,
                buttons: st.buttons,
            });
            if let Some(ch) = children {
                layout_controls(hwnd, ch);
            }
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_DRAWITEM => LRESULT(
            super::settings::paint::action(hwnd, lparam, IDC_BTN_TRANSLATE as i32),
        ),
        theme::CHANGED => {
            theme::apply(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xffff) as u32;
            let body = create_ui_font(dpi, 15, FW_NORMAL.0 as i32);
            let heading = create_ui_font(dpi, 14, FW_SEMIBOLD.0 as i32);
            let (labels, fields, buttons, old) = {
                let Ok(mut st) = cell.try_borrow_mut() else {
                    return LRESULT(0);
                };
                (
                    [st.engine_label, st.lang_label, st.ocr_label, st.trans_label],
                    [st.engine_combo, st.lang_combo, st.ocr_edit, st.trans_edit],
                    st.buttons,
                    [
                        std::mem::replace(&mut st.body_font, body),
                        std::mem::replace(&mut st.label_font, heading),
                    ],
                )
            };
            for child in fields.iter().chain(&buttons) {
                apply_font(*child, body);
            }
            for child in labels {
                apply_font(child, heading);
            }
            for font in old {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
            theme::fit(hwnd, *(lparam.0 as *const RECT));
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            theme::minimum(hwnd, lparam, MIN_WIDTH, MIN_HEIGHT);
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
            let field = matches!(msg, WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT)
                || ctrl == st.ocr_edit
                || ctrl == st.trans_edit;
            let bg = if field { theme::SURFACE } else { theme::BG };
            LRESULT(theme::brush(dc, bg, theme::INK).0 as isize)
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
            if ctrl_id == IDC_OCR_EDIT
                && notify_code == windows::Win32::UI::WindowsAndMessaging::EN_CHANGE as usize
            {
                let handles = cell.try_borrow_mut().ok().and_then(|mut st| {
                    st.last_translated_source.take()?;
                    st.latest_request_id.fetch_add(1, Ordering::AcqRel);
                    st.last_target_lang = None;
                    st.last_translation_failed = true;
                    Some((st.trans_label, st.trans_edit))
                });
                if let Some((label, edit)) = handles {
                    enable_copy_translation(hwnd, false);
                    set_window_text_utf8(edit, "");
                    set_window_text_utf8(label, "原文已更改，请重新翻译");
                }
                return LRESULT(0);
            }
            if notify_code == CBN_SELCHANGE_CODE {
                match ctrl_id {
                    IDC_COMBO_ENGINE => {
                        let combos = cell
                            .try_borrow()
                            .ok()
                            .map(|st| (st.engine_combo, st.lang_combo));
                        if let Some((engine_combo, lang_combo)) = combos {
                            let engine_id = get_selected_option_id(
                                engine_combo,
                                translate::TRANSLATE_ENGINES,
                            );
                            let lang_id =
                                get_selected_option_id(lang_combo, translate::TARGET_LANGUAGES);
                            if let Ok(mut st) = cell.try_borrow_mut() {
                                st.config.translate_engine = engine_id.to_string();
                            }
                            let saved = AppConfig::load().and_then(|mut cfg| {
                                cfg.translate_engine = engine_id.to_string();
                                cfg.save()
                            });
                            let owner = cell.try_borrow().ok().map(|st| st.owner_hwnd);
                            if let Some(owner) = owner {
                                match saved {
                                    Ok(()) => {
                                        let index = find_option_index(
                                            translate::TRANSLATE_ENGINES,
                                            engine_id,
                                        );
                                        SendMessageW(
                                            owner,
                                            crate::WM_SET_ENGINE,
                                            WPARAM(index),
                                            LPARAM(0),
                                        );
                                    }
                                    Err(err) => crate::platform::tray::show_balloon_tip(
                                        owner,
                                        "翻译引擎设置未保存",
                                        &err,
                                    ),
                                }
                            }
                            start_translation(hwnd, cell, Some(engine_id), lang_id);
                        }
                        return LRESULT(0);
                    }
                    IDC_COMBO_LANG => {
                        let combos = cell
                            .try_borrow()
                            .ok()
                            .map(|st| (st.engine_combo, st.lang_combo));
                        if let Some((engine_combo, lang_combo)) = combos {
                            let engine_id = get_selected_option_id(
                                engine_combo,
                                translate::TRANSLATE_ENGINES,
                            );
                            let lang_id =
                                get_selected_option_id(lang_combo, translate::TARGET_LANGUAGES);
                            if let Ok(mut st) = cell.try_borrow_mut() {
                                st.config.translate_target_lang = lang_id.to_string();
                            }
                            start_translation(hwnd, cell, Some(engine_id), lang_id);
                        }
                        return LRESULT(0);
                    }
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            if notify_code != BN_CLICKED_CODE {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            match ctrl_id {
                IDC_BTN_COPY_OCR => {
                    let handles = cell.try_borrow().ok().map(|st| (st.ocr_edit, st.ocr_label));
                    if let Some((ocr_edit, ocr_label)) = handles {
                        let text = get_window_text_utf8(ocr_edit);
                        if !text.trim().is_empty() {
                            let status = if clipboard::copy_text_to_clipboard(hwnd, &text).is_ok() {
                                "识别原文 (OCR)  ✓ 已复制"
                            } else {
                                "识别原文 (OCR)  复制失败，请重试"
                            };
                            set_window_text_utf8(ocr_label, status);
                        }
                    }
                    LRESULT(0)
                }
                IDC_BTN_COPY_TRANS => {
                    let handles = cell
                        .try_borrow()
                        .ok()
                        .filter(|st| !st.last_translation_failed)
                        .map(|st| (st.trans_edit, st.trans_label));
                    if let Some((trans_edit, trans_label)) = handles {
                        let text = get_window_text_utf8(trans_edit);
                        let trimmed = text.trim();
                        if !trimmed.is_empty() && trimmed != TRANSLATING_PLACEHOLDER {
                            let status = if clipboard::copy_text_to_clipboard(hwnd, trimmed).is_ok() {
                                "翻译结果  ✓ 已复制"
                            } else {
                                "翻译结果  复制失败，请重试"
                            };
                            set_window_text_utf8(trans_label, status);
                        }
                    }
                    LRESULT(0)
                }
                IDC_BTN_TRANSLATE => {
                    let info = cell.try_borrow().ok().map(|st| {
                        (
                            st.ocr_edit,
                            st.engine_combo,
                            st.lang_combo,
                            st.last_target_lang.clone(),
                            st.last_translated_source.clone(),
                            st.last_translation_failed,
                            st.config.translate_target_lang.clone(),
                        )
                    });
                    if let Some((
                        ocr_edit,
                        engine_combo,
                        lang_combo,
                        last_target,
                        last_source,
                        last_failed,
                        configured_target,
                    )) = info
                    {
                        let text = get_window_text_utf8(ocr_edit);
                        let engine_id =
                            get_selected_option_id(engine_combo, translate::TRANSLATE_ENGINES);
                        let next_target = next_toggle_target(
                            last_target.as_deref(),
                            last_source.as_deref(),
                            last_failed,
                            &text,
                            &configured_target,
                        );
                        select_combobox_by_id(
                            lang_combo,
                            translate::TARGET_LANGUAGES,
                            next_target,
                        );
                        start_translation(hwnd, cell, Some(engine_id), next_target);
                    }
                    LRESULT(0)
                }
                IDC_BTN_PIN => {
                    let info = cell.try_borrow().ok().map(|st| {
                        (
                            st.owner_hwnd,
                            st.ocr_edit,
                            st.trans_edit,
                            st.last_translation_failed,
                        )
                    });
                    if let Some((owner, ocr_edit, trans_edit, failed)) = info {
                        let ocr = get_window_text_utf8(ocr_edit);
                        let trans = get_window_text_utf8(trans_edit);
                        if let Some(text) = select_pin_text(&ocr, &trans, failed) {
                            store_pending_pin_text(text);
                            if !owner.is_invalid() && IsWindow(owner).as_bool() {
                                let _ = PostMessageW(
                                    owner,
                                    WM_PIN_TEXT_REQUEST,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                    LRESULT(0)
                }
                IDC_BTN_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_AI_OCR_DONE => {
            let (result, auto, cfg, label, edit, engine, lang, owner) = {
                let Ok(mut st) = cell.try_borrow_mut() else {
                    return LRESULT(0);
                };
                let Some((rx, auto)) = &st.ai_request else {
                    return LRESULT(0);
                };
                let Ok(result) = rx.try_recv() else {
                    return LRESULT(0);
                };
                let auto = *auto;
                st.ai_request = None;
                (
                    result,
                    auto,
                    st.config.clone(),
                    st.ocr_label,
                    st.ocr_edit,
                    st.engine_combo,
                    st.lang_combo,
                    st.owner_hwnd,
                )
            };
            for control in [edit, engine, lang] {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(control, true);
            }
            match result {
                Ok(text) if !text.trim().is_empty() => {
                    set_window_text_utf8(label, "识别原文（AI）");
                    set_window_text_utf8(edit, &to_crlf(&text));
                    if auto {
                        start_translation(
                            hwnd,
                            cell,
                            Some(&cfg.translate_engine),
                            &cfg.translate_target_lang,
                        );
                    }
                }
                Ok(_) => set_window_text_utf8(label, "AI 未识别到文字"),
                Err(err) => {
                    set_window_text_utf8(label, "AI 识别失败");
                    crate::platform::tray::show_balloon_tip(owner, "AI 识别失败", &err);
                }
            }
            LRESULT(0)
        }
        WM_APP_TRANSLATE_DONE => {
            let info = cell.try_borrow().ok().map(|st| {
                (
                    Arc::clone(&st.pending_result),
                    Arc::clone(&st.latest_request_id),
                    st.trans_label,
                    st.trans_edit,
                )
            });
            if let Some((pending, latest_req, trans_label, trans_edit)) = info {
                let item = pending.lock().ok().and_then(|mut guard| guard.take());
                if let Some((req_id, res)) = item {
                    if req_id == latest_req.load(Ordering::Acquire) {
                        let (failed, label_text, body_text) = match res {
                            Ok(tr) => (
                                false,
                                format!(
                                    "翻译结果 — {}（{}）",
                                    engine_display_name(&tr.engine),
                                    target_display_name(&tr.target_lang)
                                ),
                                to_crlf(&tr.translated_text),
                            ),
                            Err(err) => (true, "翻译结果（失败）".to_string(), to_crlf(&err)),
                        };
                        if let Ok(mut st) = cell.try_borrow_mut() {
                            st.last_translation_failed = failed;
                        }
                        // Borrow dropped before SetWindowTextW so WM_CTLCOLORSTATIC succeeds.
                        set_window_text_utf8(trans_label, &label_text);
                        set_window_text_utf8(trans_edit, &body_text);
                        enable_copy_translation(hwnd, !failed);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Ok(st) = cell.try_borrow() {
                st.cancelled.store(true, Ordering::Release);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a native OCR result window"]
    fn editing_source_invalidates_old_translation() {
        unsafe {
            use windows::Win32::UI::{Controls::EM_REPLACESEL, WindowsAndMessaging::DestroyWindow};
            let hwnd = show_result(
                HWND::default(),
                "before".into(),
                None,
                false,
                AppConfig::default(),
            );
            assert!(!hwnd.is_invalid());
            let cell =
                &*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ResultWindowState>);
            let (source, trans, request) = {
                let mut st = cell.borrow_mut();
                st.last_translated_source = Some("before".into());
                (st.ocr_edit, st.trans_edit, st.latest_request_id.clone())
            };
            set_window_text_utf8(trans, "old translation");
            let old = request.load(Ordering::Acquire);
            SendMessageW(
                source,
                EM_REPLACESEL,
                WPARAM(1),
                LPARAM(w!("edited").as_ptr() as isize),
            );
            assert!(request.load(Ordering::Acquire) > old);
            assert!(get_window_text_utf8(trans).is_empty());
            assert!(cell.borrow().last_translation_failed);
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn pending_pin_text_store_and_take_roundtrip() {
        let _ = take_pending_pin_text();
        store_pending_pin_text("测试贴图文本".to_string());
        assert_eq!(take_pending_pin_text(), Some("测试贴图文本".to_string()));
        assert_eq!(take_pending_pin_text(), None);
    }

    #[test]
    fn crlf_conversion_roundtrips_cleanly() {
        assert_eq!(to_crlf("a\nb\nc"), "a\r\nb\r\nc");
        assert_eq!(to_crlf("a\r\nb\rc"), "a\r\nb\r\nc");
        assert_eq!(from_crlf("a\r\nb\r\nc"), "a\nb\nc");
    }

    #[test]
    fn next_toggle_target_alternates_and_handles_edits_and_retries() {
        assert_eq!(
            next_toggle_target(Some("fr"), Some("Hi"), false, "Hi", "fr"),
            "fr"
        );
        // Initial translation (no prior source) auto-detects target language.
        assert_eq!(
            next_toggle_target(None, None, false, "Hello world", "auto"),
            "zh-CN"
        );
        assert_eq!(
            next_toggle_target(None, None, false, "你好世界", "auto"),
            "en"
        );
        // Same source, previous succeeded -> toggles cleanly between zh-CN and en.
        assert_eq!(
            next_toggle_target(Some("zh-CN"), Some("Hello"), false, "Hello", "auto"),
            "en"
        );
        assert_eq!(
            next_toggle_target(Some("en"), Some("Hello"), false, "Hello", "auto"),
            "zh-CN"
        );
        // Same source, previous failed -> retries the same target instead of flipping.
        assert_eq!(
            next_toggle_target(Some("zh-CN"), Some("Hello"), true, "Hello", "auto"),
            "zh-CN"
        );
        // User edited OCR text -> re-detects target language fresh from the new text.
        assert_eq!(
            next_toggle_target(Some("zh-CN"), Some("Hello"), false, "Good morning", "auto"),
            "zh-CN"
        );
        assert_eq!(
            next_toggle_target(Some("en"), Some("你好"), false, "Hello again", "auto"),
            "zh-CN"
        );
    }

    #[test]
    fn select_pin_text_prefers_valid_translation_and_falls_back_to_ocr() {
        assert_eq!(
            select_pin_text("Hello", "你好", false),
            Some("你好".to_string())
        );
        assert_eq!(
            select_pin_text("Hello", TRANSLATING_PLACEHOLDER, false),
            Some("Hello".to_string())
        );
        assert_eq!(
            select_pin_text("Hello", "翻译失败：网络超时", true),
            Some("Hello".to_string())
        );
        assert_eq!(select_pin_text("  ", "  ", false), None);
    }

    #[test]
    fn compute_layout_produces_non_overlapping_controls() {
        for &(w, h, dpi) in &[(560, 510, 96), (460, 390, 96), (900, 720, 144)] {
            let layout = compute_layout(w, h, dpi);
            assert!(layout.engine_label.w > 0 && layout.engine_combo.w > 0);
            assert!(layout.lang_label.w > 0 && layout.lang_combo.w > 0);
            assert!(layout.combo_drop_h > layout.engine_combo.h);
            assert!(layout.engine_label.x + layout.engine_label.w <= layout.engine_combo.x);
            assert!(layout.engine_combo.x + layout.engine_combo.w <= layout.lang_label.x);
            assert!(layout.lang_label.x + layout.lang_label.w <= layout.lang_combo.x);
            assert!(layout.lang_combo.x + layout.lang_combo.w <= w);
            assert!(layout.engine_combo.y + layout.engine_combo.h <= layout.ocr_label.y);
            assert!(layout.ocr_edit.w > 0 && layout.ocr_edit.h > 0);
            assert!(layout.trans_edit.w > 0 && layout.trans_edit.h > 0);
            assert!(layout.ocr_label.y + layout.ocr_label.h <= layout.ocr_edit.y);
            assert!(layout.ocr_edit.y + layout.ocr_edit.h <= layout.trans_label.y);
            assert!(layout.trans_label.y + layout.trans_label.h <= layout.trans_edit.y);
            assert!(layout.trans_edit.y + layout.trans_edit.h <= layout.buttons[0].y);
            for pair in layout.buttons.windows(2) {
                assert!(pair[0].x + pair[0].w <= pair[1].x);
            }
            let last_btn = layout.buttons[4];
            assert!(last_btn.x + last_btn.w <= w);
            assert!(last_btn.y + last_btn.h <= h);
        }
    }

    #[test]
    fn find_option_index_and_engine_display_name() {
        assert_eq!(find_option_index(translate::TRANSLATE_ENGINES, "auto"), 0);
        assert_eq!(find_option_index(translate::TRANSLATE_ENGINES, "YOUDAO"), 2);
        assert_eq!(find_option_index(translate::TRANSLATE_ENGINES, "unknown"), 0);
        assert_eq!(find_option_index(translate::TARGET_LANGUAGES, "ja"), 3);

        assert_eq!(engine_display_name("Google"), "Google 翻译");
        assert_eq!(engine_display_name("有道翻译"), "有道翻译");
        assert_eq!(engine_display_name("MyMemory"), "MyMemory 翻译");
        assert_eq!(engine_display_name("DeepL"), "DeepL API");
        assert_eq!(engine_display_name("OpenAI-Compatible"), "OpenAI 兼容");
    }

    #[test]
    fn stale_translation_result_cannot_overwrite_newer_request() {
        let pending: PendingTranslation = Arc::new(Mutex::new(None));
        let latest = AtomicU64::new(2);
        let cancelled = AtomicBool::new(false);

        let res2 = Ok(TranslationResult {
            source_lang: "en".to_string(),
            target_lang: "zh-CN".to_string(),
            translated_text: "新译文".to_string(),
            engine: "Google".to_string(),
        });
        let res1 = Ok(TranslationResult {
            source_lang: "en".to_string(),
            target_lang: "zh-CN".to_string(),
            translated_text: "旧译文".to_string(),
            engine: "Google".to_string(),
        });

        assert!(store_translation_if_latest(&pending, &latest, &cancelled, 2, res2));
        // Stale req 1 completing after req 2 must be rejected and must not overwrite req 2.
        assert!(!store_translation_if_latest(&pending, &latest, &cancelled, 1, res1));

        let stored = pending.lock().unwrap().take().expect("req 2 preserved");
        assert_eq!(stored.0, 2);
        assert_eq!(stored.1.unwrap().translated_text, "新译文");

        // Cancelled window must also reject writes.
        cancelled.store(true, Ordering::Release);
        assert!(!store_translation_if_latest(
            &pending,
            &latest,
            &cancelled,
            2,
            Err("ignored".to_string())
        ));
        assert!(pending.lock().unwrap().is_none());
    }
}
