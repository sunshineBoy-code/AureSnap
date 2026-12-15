//! Entry point for `AureSnap` — lightweight native Windows screenshot, annotation, OCR, and pin tool.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod annotation;
pub mod capture;
pub mod config;
mod diagnostics;
pub mod ocr;
pub mod overlay;
pub mod pin;
pub mod platform;
pub mod render;
pub mod scroll;
#[cfg(test)]
mod stress_tests;
pub mod translate;
pub mod types;
pub mod ui;
pub mod updater;
pub mod win_detect;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, IsWindow, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetWindowLongPtrW, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, IDYES, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_RESULT,
    MESSAGEBOX_STYLE, MSG, SW_SHOWNORMAL, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCCREATE, WM_NCDESTROY, WM_RBUTTONUP,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::config::AppConfig;
use crate::overlay::OverlayAction;
use crate::pin::PinManager;
use crate::platform::tray::{
    TrayIcon, HOTKEY_ID_CAPTURE, HOTKEY_ID_PIN, HOTKEY_ID_SCROLL, IDM_CAPTURE, IDM_CHECK_UPDATE,
    IDM_CLOSE_ALL_PINS, IDM_DISABLE_CLICKTHROUGH, IDM_EXIT, IDM_HOTKEY_SETTINGS, IDM_OPEN_CONFIG,
    IDM_PIN_CLIPBOARD, IDM_RELOAD_CONFIG, IDM_REPEAT, IDM_SCROLL_CAPTURE, WM_TRAY_ICON,
};
use crate::platform::{clipboard, tray};
use crate::scroll::ScrollCaptureAction;
use crate::ui::result_window::WM_PIN_TEXT_REQUEST;
use crate::updater::{UpdateCheckOutcome, UpdateInfo};
use crate::win_detect::WindowDetector;

const CONTROLLER_WINDOW_CLASS: PCWSTR = w!("JietuControllerWindow");
const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\JietuSnipasteSingleInstanceMutex");
const WM_UPDATE_CHECK_DONE: u32 = WM_APP + 310;
const WM_UPDATE_APPLY_DONE: u32 = WM_APP + 311;
const WM_SET_ENGINE: u32 = WM_APP + 312;
const WM_GET_ENGINE: u32 = WM_APP + 313;
const RELEASE_NOTES_MAX_CHARS: usize = 400;

struct UpdateCheckCompletion {
    silent: bool,
    result: Result<UpdateCheckOutcome, String>,
}

static PENDING_UPDATE_CHECKS: OnceLock<Mutex<VecDeque<UpdateCheckCompletion>>> = OnceLock::new();
static PENDING_UPDATE_APPLY: OnceLock<Mutex<Option<Result<(), String>>>> = OnceLock::new();

fn pending_update_checks() -> &'static Mutex<VecDeque<UpdateCheckCompletion>> {
    PENDING_UPDATE_CHECKS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn pending_update_apply() -> &'static Mutex<Option<Result<(), String>>> {
    PENDING_UPDATE_APPLY.get_or_init(|| Mutex::new(None))
}

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    fn acquire() -> Option<Self> {
        unsafe {
            let handle = CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

struct ControllerState {
    config: AppConfig,
    tray: Option<TrayIcon>,
    pin_manager: PinManager,
    in_capture: bool,
    waiting_capture: bool,
    capture_timer_id: usize,
    pending_repeat: bool,
    skip_tray_button_up: bool,
    update_in_progress: bool,
    shutting_down: Arc<AtomicBool>,
    taskbar_created_msg: u32,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn show_message_box(
    hwnd: HWND,
    title: &str,
    text: &str,
    flags: MESSAGEBOX_STYLE,
) -> MESSAGEBOX_RESULT {
    let title_w = to_wide_null(title);
    let text_w = to_wide_null(text);
    unsafe {
        MessageBoxW(
            hwnd,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            flags | MB_SETFOREGROUND,
        )
    }
}

fn has_update_source(cfg: &AppConfig) -> bool {
    !cfg.update_repo.trim().is_empty() || !cfg.update_manifest_url.trim().is_empty()
}

fn truncate_release_notes(notes: &str, max_chars: usize) -> String {
    let trimmed = notes.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn is_markdown_hr(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let first = compact.chars().next().unwrap_or_default();
    matches!(first, '-' | '*' | '_') && compact.chars().all(|c| c == first)
}

fn format_release_notes_for_dialog(raw: &str, max_chars: usize) -> String {
    let mut cleaned_lines: Vec<String> = Vec::new();
    let mut in_code_fence = false;
    let mut prev_blank = false;

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }

        if is_markdown_hr(trimmed) {
            break;
        }

        if trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').trim();
            if heading.starts_with("下载") {
                break;
            }
            let heading_key = heading.trim_end_matches(['：', ':']).trim();
            if heading_key.is_empty() || heading_key == "更新内容" || heading_key == "更新说明" {
                continue;
            }
            let stripped = heading
                .replace("**", "")
                .replace("__", "")
                .replace('`', "");
            if !stripped.is_empty() {
                cleaned_lines.push(stripped);
                prev_blank = false;
            }
            continue;
        }

        if trimmed.is_empty() {
            if !cleaned_lines.is_empty() && !prev_blank {
                cleaned_lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }

        let line_body = if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            format!("• {}", rest.trim())
        } else {
            trimmed.to_string()
        };

        let stripped = line_body
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        if !stripped.is_empty() {
            cleaned_lines.push(stripped);
            prev_blank = false;
        }
    }

    while cleaned_lines.last().is_some_and(|l| l.is_empty()) {
        cleaned_lines.pop();
    }

    if cleaned_lines.is_empty() {
        return String::new();
    }

    let mut result = String::new();
    let mut used_chars = 0usize;
    let mut truncated = false;

    for line in cleaned_lines {
        let line_chars = line.chars().count();
        let sep_chars = if result.is_empty() { 0 } else { 1 };
        if used_chars + sep_chars + line_chars > max_chars {
            if result.is_empty() {
                return truncate_release_notes(&line, max_chars);
            }
            truncated = true;
            break;
        }
        if !result.is_empty() {
            result.push('\n');
            used_chars += 1;
        }
        result.push_str(&line);
        used_chars += line_chars;
    }

    let result = result.trim_end().to_string();
    if truncated {
        format!("{result}\n...")
    } else {
        result
    }
}

fn format_update_available_prompt(info: &UpdateInfo, current_version: &str) -> String {
    let notes = format_release_notes_for_dialog(&info.notes, RELEASE_NOTES_MAX_CHARS);
    if notes.is_empty() {
        format!(
            "发现新版本 v{}（当前 v{}）。\n\n是否立即下载并自动更新重启？",
            info.version, current_version
        )
    } else {
        format!(
            "发现新版本 v{}（当前 v{}）。\n\n更新内容：\n{}\n\n是否立即下载并自动更新重启？",
            info.version, current_version, notes
        )
    }
}

fn with_controller_state<R>(
    hwnd: HWND,
    f: impl FnOnce(&RefCell<ControllerState>) -> R,
) -> Option<R> {
    if unsafe { !IsWindow(hwnd).as_bool() } {
        return None;
    }
    let state_ptr =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ControllerState> };
    if state_ptr.is_null() {
        return None;
    }
    let cell = unsafe { &*state_ptr };
    Some(f(cell))
}

fn spawn_silent_startup_update_check(
    hwnd: HWND,
    cfg: AppConfig,
    shutting_down: Arc<AtomicBool>,
) {
    let hwnd_raw = hwnd.0 as usize;
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(5));
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        let result = updater::check_for_updates(&cfg);
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut queue) = pending_update_checks().lock() {
            queue.push_back(UpdateCheckCompletion {
                silent: true,
                result,
            });
        } else {
            return;
        }
        let target_hwnd = HWND(hwnd_raw as *mut c_void);
        if !shutting_down.load(Ordering::Acquire) && unsafe { IsWindow(target_hwnd).as_bool() } {
            unsafe {
                let _ = PostMessageW(target_hwnd, WM_UPDATE_CHECK_DONE, WPARAM(0), LPARAM(0));
            }
        }
    });
}

fn trigger_check_for_updates(hwnd: HWND, cell: &RefCell<ControllerState>) {
    let (mut cfg, shutting_down) = {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return;
        };
        if state.update_in_progress {
            drop(state);
            tray::show_balloon_tip(hwnd, "AureSnap", "正在检查或下载更新，请稍候...");
            return;
        }
        state.update_in_progress = true;
        (state.config.clone(), Arc::clone(&state.shutting_down))
    };

    // Pick up update source edits saved to config.toml without forcing an extra reload click.
    if let Ok(content) = std::fs::read_to_string(config::config_path()) {
        if let Ok(disk_cfg) = toml::from_str::<AppConfig>(&content) {
            cfg.update_repo = disk_cfg.update_repo;
            cfg.update_manifest_url = disk_cfg.update_manifest_url;
            cfg.auto_check_updates = disk_cfg.auto_check_updates;
        }
    }

    let hwnd_raw = hwnd.0 as usize;
    thread::spawn(move || {
        let result = updater::check_for_updates(&cfg);
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut queue) = pending_update_checks().lock() {
            queue.push_back(UpdateCheckCompletion {
                silent: false,
                result,
            });
        } else {
            return;
        }
        let target_hwnd = HWND(hwnd_raw as *mut c_void);
        if !shutting_down.load(Ordering::Acquire) && unsafe { IsWindow(target_hwnd).as_bool() } {
            unsafe {
                let _ = PostMessageW(target_hwnd, WM_UPDATE_CHECK_DONE, WPARAM(0), LPARAM(0));
            }
        }
    });
}

fn start_update_download_and_apply(hwnd: HWND, info: UpdateInfo) {
    let Some(shutting_down) = with_controller_state(hwnd, |cell| {
        cell.try_borrow()
            .ok()
            .map(|state| Arc::clone(&state.shutting_down))
    })
    .flatten() else {
        return;
    };

    tray::show_balloon_tip(
        hwnd,
        "AureSnap",
        &format!("正在下载更新 v{}...", info.version),
    );

    let hwnd_raw = hwnd.0 as usize;
    thread::spawn(move || {
        let result = updater::download_and_apply_update(&info);
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = pending_update_apply().lock() {
            *guard = Some(result);
        } else {
            return;
        }
        let target_hwnd = HWND(hwnd_raw as *mut c_void);
        if !shutting_down.load(Ordering::Acquire) && unsafe { IsWindow(target_hwnd).as_bool() } {
            unsafe {
                let _ = PostMessageW(target_hwnd, WM_UPDATE_APPLY_DONE, WPARAM(0), LPARAM(0));
            }
        }
    });
}

fn set_update_in_progress(hwnd: HWND, in_progress: bool) {
    let _ = with_controller_state(hwnd, |cell| {
        if let Ok(mut state) = cell.try_borrow_mut() {
            state.update_in_progress = in_progress;
        }
    });
}

fn handle_update_check_done(hwnd: HWND) {
    loop {
        let next = pending_update_checks()
            .lock()
            .ok()
            .and_then(|mut queue| queue.pop_front());
        let Some(completion) = next else {
            break;
        };

        if completion.silent {
            if let Ok(UpdateCheckOutcome::Available(info)) = completion.result {
                let busy = with_controller_state(hwnd, |cell| {
                    cell.try_borrow()
                        .map(|state| state.update_in_progress)
                        .unwrap_or(false)
                })
                .unwrap_or(false);
                if !busy {
                    tray::show_balloon_tip(
                        hwnd,
                        "AureSnap 发现新版本",
                        &format!(
                            "检测到新版本 v{}（当前 v{}），右键托盘选择「更多 → 检查更新」即可升级。",
                            info.version,
                            updater::CURRENT_VERSION
                        ),
                    );
                }
            }
            continue;
        }

        // No RefCell borrow is held across any MessageBoxW or open_config_file call.
        match completion.result {
            Ok(UpdateCheckOutcome::NotConfigured) => {
                let resp = show_message_box(
                    hwnd,
                    "AureSnap — 检查更新",
                    "尚未配置自动更新源。\n\n请在配置文件中设置 update_repo（例如 \"owner/jietu\"）或 update_manifest_url。\n\n是否立即打开配置文件？",
                    MB_YESNO | MB_ICONINFORMATION,
                );
                set_update_in_progress(hwnd, false);
                if resp == IDYES {
                    let _ = with_controller_state(hwnd, |cell| {
                        open_config_file(hwnd, cell);
                    });
                }
            }
            Ok(UpdateCheckOutcome::UpToDate { current }) => {
                let _ = show_message_box(
                    hwnd,
                    "AureSnap — 检查更新",
                    &format!("AureSnap 当前已是最新版本 (v{current})。"),
                    MB_OK | MB_ICONINFORMATION,
                );
                set_update_in_progress(hwnd, false);
            }
            Ok(UpdateCheckOutcome::Available(info)) => {
                let prompt = format_update_available_prompt(&info, updater::CURRENT_VERSION);
                let resp = show_message_box(
                    hwnd,
                    "AureSnap — 发现新版本",
                    &prompt,
                    MB_YESNO | MB_ICONINFORMATION,
                );
                if resp == IDYES {
                    // Keep update_in_progress = true while downloading & applying the update.
                    start_update_download_and_apply(hwnd, info);
                } else {
                    set_update_in_progress(hwnd, false);
                }
            }
            Err(err) => {
                let _ = show_message_box(
                    hwnd,
                    "AureSnap — 检查更新",
                    &format!("检查更新失败：{err}"),
                    MB_OK | MB_ICONWARNING,
                );
                set_update_in_progress(hwnd, false);
            }
        }
    }
}

fn handle_update_apply_done(hwnd: HWND) {
    let result = pending_update_apply()
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let Some(result) = result else {
        return;
    };

    match result {
        Ok(()) => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        Err(err) => {
            set_update_in_progress(hwnd, false);
            let _ = show_message_box(
                hwnd,
                "AureSnap — 自动更新",
                &format!("自动更新失败：{err}"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn dispatch_scroll_action(
    hwnd: HWND,
    cell: &RefCell<ControllerState>,
    result: Result<ScrollCaptureAction, String>,
    cfg: &AppConfig,
) {
    match result {
        Ok(ScrollCaptureAction::Cancelled) => {}
        Ok(ScrollCaptureAction::CopyToClipboard(img)) => {
            let img = Arc::new(img);
            ui::history::record(hwnd, img.clone(), cfg);
            tray::auto_save(hwnd, &img, cfg);
            if let Err(err) = clipboard::copy_image_to_clipboard(&img) {
                tray::show_balloon_tip(hwnd, "图片复制失败", &err);
            }
        }
        Ok(ScrollCaptureAction::SaveToFile(img)) => {
            if tray::save_with_retry(hwnd, &img, &cfg.default_save_format, cfg.jpeg_quality) {
                ui::history::record(hwnd, Arc::new(img), cfg);
            }
        }
        Ok(ScrollCaptureAction::PinToScreen {
            image,
            screen_x,
            screen_y,
        }) => {
            let image = Arc::new(image);
            ui::history::record(hwnd, image.clone(), cfg);
            tray::auto_save(hwnd, &image, cfg);
            create_pin(hwnd, cell, image, screen_x, screen_y);
        }
        Err(err) => {
            tray::show_balloon_tip(hwnd, "AureSnap · 滚动截图", &format!("滚动截图失败：{err}"));
        }
    }
}

fn trigger_scroll_capture(hwnd: HWND, cell: &RefCell<ControllerState>) {
    let cfg = {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return;
        };
        if state.waiting_capture {
            tray::show_balloon_tip(hwnd, "正在等待延迟截图", "请先按截图快捷键取消");
            return;
        }
        if state.in_capture {
            return;
        }
        state.in_capture = true;
        state.config.clone()
    };

    let detector = WindowDetector::snapshot(None);
    let selected_region = match capture::capture_virtual_screen()
        .and_then(|screen| overlay::run_scroll_region_selector(screen, detector, &cfg))
    {
        Ok(region) => region,
        Err(err) => {
            tray::show_balloon_tip(hwnd, "无法启动滚动截图", &err);
            None
        }
    };

    let scroll_result = selected_region.map(|region| scroll::run_scroll_capture(region, &cfg));

    if let Ok(mut state) = cell.try_borrow_mut() {
        state.in_capture = false;
    }

    if let Some(res) = scroll_result {
        dispatch_scroll_action(hwnd, cell, res, &cfg);
    }
}

fn trigger_capture(hwnd: HWND, cell: &RefCell<ControllerState>) {
    request_capture(hwnd, cell, false);
}

fn request_capture(hwnd: HWND, cell: &RefCell<ControllerState>, repeat: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
    let Ok(mut state) = cell.try_borrow_mut() else {
        return;
    };
    if state.in_capture {
        return;
    }
    if state.waiting_capture {
        if repeat {
            state.pending_repeat = true;
            drop(state);
            tray::show_balloon_tip(hwnd, "AureSnap", "倒计时结束后将重复上次截图区域");
            return;
        }
        unsafe {
            let _ = KillTimer(hwnd, state.capture_timer_id);
        }
        state.waiting_capture = false;
        state.pending_repeat = false;
        drop(state);
        tray::show_balloon_tip(hwnd, "AureSnap", "已取消延迟截图");
        return;
    }
    let delay = state.config.capture_delay_secs;
    if matches!(delay, 3 | 5 | 10) {
        // KillTimer does not remove WM_TIMER messages already in the queue.
        state.capture_timer_id = state.capture_timer_id.wrapping_add(1).max(1);
        let timer = unsafe { SetTimer(hwnd, state.capture_timer_id, delay * 1000, None) };
        if timer != 0 {
            state.waiting_capture = true;
            state.pending_repeat = repeat;
        } else {
            drop(state);
            tray::show_balloon_tip(hwnd, "延迟截图失败", "无法启动计时器");
        }
        return;
    }
    drop(state);
    capture_now(hwnd, cell, repeat);
}

fn trigger_repeat_capture(hwnd: HWND, cell: &RefCell<ControllerState>) {
    if !overlay::has_last_region() {
        tray::show_balloon_tip(hwnd, "无法重复截图", "没有可用的上次截图区域");
        return;
    }
    request_capture(hwnd, cell, true);
}

fn capture_now(hwnd: HWND, cell: &RefCell<ControllerState>, repeat: bool) {
    // Observe dispatch in timer tests without capturing the user's desktop.
    #[cfg(test)]
    if tests::record_capture_request(repeat) {
        return;
    }
    let cfg = {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return;
        };
        if state.in_capture || state.waiting_capture {
            return;
        }
        state.in_capture = true;
        state.config.clone()
    };

    // Snapshot windows and capture desktop before creating the overlay window,
    // with no RefCell borrow held across the modal overlay message loop.
    let detector = WindowDetector::snapshot(None);
    let action = match capture::capture_virtual_screen().and_then(|screen| {
        if repeat {
            overlay::repeat_capture(screen, detector, &cfg)
        } else {
            overlay::run_capture_overlay(screen, detector, &cfg)
        }
    }) {
        Ok(action) => action,
        Err(err) => {
            tray::show_balloon_tip(hwnd, "无法启动截图", &err);
            OverlayAction::Cancelled
        }
    };

    if let OverlayAction::StartScrollCapture { region_screen } = action {
        // Keep in_capture true (with no RefCell borrow held) across the scroll capture session.
        let scroll_res = scroll::run_scroll_capture(region_screen, &cfg);
        if let Ok(mut state) = cell.try_borrow_mut() {
            state.in_capture = false;
        }
        dispatch_scroll_action(hwnd, cell, scroll_res, &cfg);
        return;
    }

    if let Ok(mut state) = cell.try_borrow_mut() {
        state.in_capture = false;
    }

    match action {
        OverlayAction::Cancelled => {}
        OverlayAction::CopyToClipboard(img) => {
            let img = Arc::new(img);
            ui::history::record(hwnd, img.clone(), &cfg);
            tray::auto_save(hwnd, &img, &cfg);
            if let Err(err) = clipboard::copy_image_to_clipboard(&img) {
                tray::show_balloon_tip(hwnd, "图片复制失败", &err);
            }
        }
        OverlayAction::SaveToFile(img) => {
            if tray::save_with_retry(hwnd, &img, &cfg.default_save_format, cfg.jpeg_quality) {
                ui::history::record(hwnd, Arc::new(img), &cfg);
            }
        }
        OverlayAction::PinToScreen {
            image,
            screen_x,
            screen_y,
        } => {
            let image = Arc::new(image);
            ui::history::record(hwnd, image.clone(), &cfg);
            tray::auto_save(hwnd, &image, &cfg);
            create_pin(hwnd, cell, image, screen_x, screen_y);
        }
        OverlayAction::CopyColor(color_text) => {
            if let Err(err) = clipboard::copy_text_to_clipboard(hwnd, &color_text) {
                tray::show_balloon_tip(hwnd, "取色复制失败", &err);
            }
        }
        OverlayAction::Ai(image) => ui::assistant::show(hwnd,image),
        OverlayAction::Ocr {
            image,
            auto_translate,
        } => match AppConfig::load() {
            Ok(current) => {
                ui::result_window::recognize_selection(hwnd, image, auto_translate, current)
            }
            Err(err) => tray::show_balloon_tip(hwnd, "识别已取消", &err),
        },
        OverlayAction::StartScrollCapture { .. } => {}
    }
}

fn create_pin(
    hwnd: HWND,
    cell: &RefCell<ControllerState>,
    img: Arc<types::CapturedImage>,
    x: i32,
    y: i32,
) {
    // Avoid exceeding the Direct2D bitmap height on very long captures.
    if img.height > 16_384 {
        for (i, top) in (0..img.height).step_by(8192).enumerate() {
            if let Some(part) = img.crop(types::RectI::new(
                0,
                top as i32,
                img.width as i32,
                (top + 8192).min(img.height) as i32,
            )) {
                let offset = 20 * i as i32;
                create_pin(hwnd, cell, Arc::new(part), x + offset, y + offset);
            }
        }
        return;
    }
    let result = match cell.try_borrow_mut() {
        Ok(mut state) => {
            let st = &mut *state;
            st.pin_manager.create_pin(img, x, y, &st.config)
        }
        Err(_) => Err("程序正忙，请稍后重试".to_string()),
    };
    if let Err(err) = result {
        tray::show_balloon_tip(hwnd, "创建贴图失败", &err);
    }
}

fn pin_at_cursor(
    hwnd: HWND,
    cell: &RefCell<ControllerState>,
    image: Result<types::CapturedImage, String>,
) {
    let img = match image {
        Ok(img) => img,
        Err(err) => {
            tray::show_balloon_tip(hwnd, "贴图失败", &err);
            return;
        }
    };
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        tray::show_balloon_tip(hwnd, "贴图失败", "无法获取鼠标位置");
        return;
    }
    let work = pin::work_area(pt.x, pt.y);
    let x = (pt.x - (img.width as i32) / 2).max(work.left);
    let y = (pt.y - (img.height as i32) / 2).max(work.top);
    create_pin(hwnd, cell, Arc::new(img), x, y);
}

fn register_hotkeys_with_feedback(hwnd: HWND, cfg: &AppConfig) {
    if let Err(err_msg) = tray::register_app_hotkeys(hwnd, cfg) {
        tray::show_balloon_tip(
            hwnd,
            "AureSnap · 热键冲突",
            &format!(
                "部分快捷键注册失败，可能已被其他程序占用：{err_msg}\n请左键单击托盘图标，在「设置中心 → 快捷键」中修改。"
            ),
        );
    }
}

fn clipboard_pin_image() -> Result<types::CapturedImage, String> {
    let image = clipboard::read_image_from_clipboard();
    if let Ok(Some(img)) = image {
        return Ok(img);
    }
    match clipboard::read_text_from_clipboard() {
        Ok(Some(text)) if !text.trim().is_empty() => pin::render_text_to_pin_image(&text)
            .map_err(|e| format!("无法生成文字贴图：{e}")),
        Ok(_) if image.is_ok() => Err("剪贴板中没有可用的图片或文字".into()),
        _ => Err("无法读取剪贴板，请重新复制后重试".into()),
    }
}

fn save_hotkeys(hwnd: HWND, next: AppConfig) -> Result<(), String> {
    with_controller_state(hwnd, |cell| {
        let mut state = cell.try_borrow_mut().map_err(|_| "程序正忙，请稍后重试")?;
        replace_hotkeys(hwnd, &state.config, &next, || next.save())?;
        let values = ui::hotkey_window::extract_form_values(&next);
        for (row, value) in ui::hotkey_window::HOTKEY_ROWS.iter().zip(values) {
            row.field.write_to(&mut state.config, value);
        }
        Ok(())
    })
    .ok_or("无法访问主窗口")?
}

fn replace_hotkeys(
    hwnd: HWND,
    previous: &AppConfig,
    next: &AppConfig,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    tray::unregister_app_hotkeys(hwnd);
    let result = tray::register_app_hotkeys(hwnd, next).and_then(|_| persist());
    if let Err(err) = result {
        tray::unregister_app_hotkeys(hwnd);
        return Err(match tray::register_app_hotkeys(hwnd, previous) {
            Ok(()) => format!("已恢复原快捷键，请修改配置后重试。{err}"),
            Err(old) => format!("原快捷键未完全恢复：{old}。新配置错误：{err}"),
        });
    }
    Ok(())
}

fn reload_config_and_hotkeys(hwnd: HWND, cell: &RefCell<ControllerState>, success_msg: &str) {
    use ui::hotkey_window::{apply_and_validate_form, extract_form_values};

    let new_cfg = match AppConfig::load().and_then(|cfg| {
        apply_and_validate_form(&cfg, &extract_form_values(&cfg))
    }) {
        Ok(cfg) => cfg,
        Err(err) => {
            tray::show_balloon_tip(hwnd, "配置未生效", &err);
            return;
        }
    };
    let Ok(mut state) = cell.try_borrow_mut() else {
        tray::show_balloon_tip(hwnd, "配置未生效", "程序正忙，请稍后重试");
        return;
    };
    if let Err(message) = replace_hotkeys(hwnd, &state.config, &new_cfg, || Ok(())) {
        drop(state);
        tray::show_balloon_tip(hwnd, "配置未生效", &message);
        return;
    }
    let clear_pins = state.config.restore_pins && !new_cfg.restore_pins;
    let clear_history = !new_cfg.capture_history
        && (state.config.capture_history || ui::history::cleanup_pending());
    let theme = new_cfg.theme.clone();
    state.config = new_cfg;
    drop(state);
    ui::theme::set(&theme);
    let mut cleanup_error = None;
    if clear_pins {
        cleanup_error = PinManager::clear_session().err();
    }
    if clear_history {
        if let Err(e) = ui::history::clear() {
            tray::show_balloon_tip(hwnd, "清除历史记录失败", &e);
            return;
        }
    }
    if let Some(err) = cleanup_error {
        tray::show_balloon_tip(hwnd, "清除贴图记录失败", &err);
        return;
    }
    tray::show_balloon_tip(hwnd, "AureSnap", success_msg);
}

fn open_config_file(hwnd: HWND, cell: &RefCell<ControllerState>) {
    let path = config::config_path();
    if matches!(path.try_exists(), Ok(false)) {
        if let Ok(state) = cell.try_borrow() {
            if let Err(err) = state.config.save() {
                tray::show_balloon_tip(hwnd, "配置创建失败", &err);
                return;
            }
        }
    }
    let wide_path: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            hwnd,
            w!("open"),
            PCWSTR(wide_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

unsafe extern "system" fn controller_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut RefCell<ControllerState>;
        if !state_ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ControllerState>;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        // The outer message loop owns the state, including during nested modal dispatch.
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    // Handle async updater completions before borrowing state_ptr so no &RefCell
    // reference remains alive across modal MessageBoxW loops.
    if msg == WM_UPDATE_CHECK_DONE {
        handle_update_check_done(hwnd);
        return LRESULT(0);
    }
    if msg == WM_UPDATE_APPLY_DONE {
        handle_update_apply_done(hwnd);
        return LRESULT(0);
    }

    let cell = &*state_ptr;

    let taskbar_created_msg = cell
        .try_borrow()
        .map(|s| s.taskbar_created_msg)
        .unwrap_or(0);
    if taskbar_created_msg != 0 && msg == taskbar_created_msg {
        if let Ok(mut state) = cell.try_borrow_mut() {
            state.tray = None;
        }
        let recreated = TrayIcon::new(hwnd).ok();
        if let Ok(mut state) = cell.try_borrow_mut() {
            state.tray = recreated;
        }
        return LRESULT(0);
    }

    match msg {
        windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE
        | windows::Win32::UI::WindowsAndMessaging::WM_THEMECHANGED => {
            ui::theme::refresh();
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return LRESULT(0);
            };
            if !state.waiting_capture || wparam.0 != state.capture_timer_id {
                return LRESULT(0);
            }
            let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(hwnd, wparam.0);
            state.waiting_capture = false;
            let repeat = std::mem::take(&mut state.pending_repeat);
            if !state.in_capture {
                drop(state);
                capture_now(hwnd, cell, repeat);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_ID_CAPTURE => trigger_capture(hwnd, cell),
                HOTKEY_ID_PIN => pin_at_cursor(hwnd, cell, clipboard_pin_image()),
                HOTKEY_ID_SCROLL => trigger_scroll_capture(hwnd, cell),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                // The first button-up already handled the double click.
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        state.skip_tray_button_up = event == WM_LBUTTONDBLCLK;
                    }
                }
                WM_LBUTTONUP => {
                    let skip = cell
                        .try_borrow_mut()
                        .is_ok_and(|mut state| std::mem::take(&mut state.skip_tray_button_up));
                    if !skip {
                        let _ = PostMessageW(
                            hwnd,
                            WM_COMMAND,
                            WPARAM(tray::IDM_SETTINGS as usize),
                            LPARAM(0),
                        );
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let cfg_opt = cell
                        .try_borrow()
                        .ok()
                        .filter(|s| s.tray.is_some())
                        .map(|s| (s.config.clone(), s.pin_manager.count() > 0));
                    if let Some((cfg, has_pins)) = cfg_opt {
                        tray::show_tray_context_menu_with_config(
                            hwnd,
                            &cfg,
                            overlay::has_last_region(),
                            has_pins,
                        );
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = (wparam.0 & 0xFFFF) as u32;
            match cmd {
                tray::IDM_HISTORY => {
                    let cfg = cell
                        .try_borrow()
                        .ok()
                        .filter(|s| !s.in_capture)
                        .map(|s| s.config.clone());
                    if let Some(cfg) = cfg {
                        if let Some(img) = ui::history::show(hwnd, &cfg) {
                            pin_at_cursor(hwnd, cell, Ok(img));
                        }
                    }
                }
                IDM_REPEAT => trigger_repeat_capture(hwnd, cell),
                IDM_CAPTURE => trigger_capture(hwnd, cell),
                IDM_SCROLL_CAPTURE => trigger_scroll_capture(hwnd, cell),
                IDM_PIN_CLIPBOARD => pin_at_cursor(hwnd, cell, clipboard_pin_image()),
                IDM_DISABLE_CLICKTHROUGH => {
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        state.pin_manager.disable_all_click_through();
                    }
                }
                IDM_CLOSE_ALL_PINS => {
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        state.pin_manager.close_all();
                    }
                }
                tray::IDM_SETTINGS => {
                    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetLastActivePopup, SetForegroundWindow,
                    };
                    // A modal dialog disables its owner. Bring it back instead of
                    // opening a second dialog or reporting a capture in progress.
                    if !IsWindowEnabled(hwnd).as_bool() {
                        let popup = GetLastActivePopup(hwnd);
                        if popup != hwnd {
                            let _ = SetForegroundWindow(popup);
                        }
                        return LRESULT(0);
                    }
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        if state.in_capture || state.waiting_capture {
                            tray::show_balloon_tip(hwnd, "请先完成或取消截图", "再打开设置中心");
                            return LRESULT(0);
                        }
                        state.in_capture = true;
                    } else {
                        return LRESULT(0);
                    }
                    let saved = ui::settings::show(hwnd);
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        state.in_capture = false;
                    }
                    if saved {
                        reload_config_and_hotkeys(hwnd, cell, "设置已保存并生效");
                    }
                }
                IDM_HOTKEY_SETTINGS => {
                    let cfg_opt = cell.try_borrow().ok().map(|s| s.config.clone());
                    if let Some(cfg) = cfg_opt {
                        ui::hotkey_window::show_hotkey_settings_window(hwnd, cfg);
                    }
                }
                IDM_OPEN_CONFIG => open_config_file(hwnd, cell),
                IDM_RELOAD_CONFIG => reload_config_and_hotkeys(hwnd, cell, "配置已重新加载"),
                IDM_CHECK_UPDATE => trigger_check_for_updates(hwnd, cell),
                IDM_EXIT => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_PIN_TEXT_REQUEST => {
            if let Some(text) = ui::result_window::take_pending_pin_text() {
                pin_at_cursor(hwnd, cell, pin::render_text_to_pin_image(&text));
            }
            LRESULT(0)
        }
        WM_SET_ENGINE => {
            if let Some((id, _)) = translate::TRANSLATE_ENGINES.get(wparam.0) {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.config.translate_engine = id.to_string();
                }
            }
            LRESULT(0)
        }
        WM_GET_ENGINE => {
            // Reserve zero for unavailable state so a pin can keep its snapshot.
            let index = cell.try_borrow().ok().map(|state| {
                ui::result_window::find_option_index(
                    translate::TRANSLATE_ENGINES,
                    &state.config.translate_engine,
                )
            });
            LRESULT(index.map_or(0, |i| i as isize + 1))
        }
        WM_DESTROY => {
            ui::history::flush();
            tray::unregister_app_hotkeys(hwnd);
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.shutting_down.store(true, Ordering::Release);
                if state.config.restore_pins {
                    if let Err(e) = state.pin_manager.save_session() {
                        tray::show_balloon_tip(hwnd, "贴图恢复记录未完整保存", &e);
                    }
                }
                state.pin_manager.close_all();
                state.tray = None;
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// The caller must keep state alive until the window and all callbacks have finished.
unsafe fn create_controller_window(state: &RefCell<ControllerState>) -> Option<HWND> {
    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(controller_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: CONTROLLER_WINDOW_CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return None;
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CONTROLLER_WINDOW_CLASS,
            w!("AureSnap"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND::default(),
            None,
            hinstance,
            Some(std::ptr::from_ref(state).cast()),
        )
    };

    hwnd.ok().filter(|h| !h.is_invalid())
}

fn main() {
    diagnostics::install();
    // Wait for a replaced previous instance to exit and clean up any leftover `.old` binary
    // before acquiring the single-instance mutex.
    updater::cleanup_old_binary_and_wait_arg();

    // Enable Per-Monitor DPI Awareness v2 before creating any windows.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let _com = ComGuard::init();

    // Enforce single running instance.
    let Some(_instance_guard) = SingleInstanceGuard::acquire() else {
        return;
    };

    let (cfg, config_error) = if matches!(config::config_path().try_exists(), Ok(false)) {
        let cfg = AppConfig::default();
        let error = cfg.save().err();
        (cfg, error)
    } else {
        match AppConfig::load_at_startup() {
            Ok(cfg) => (cfg, None),
            Err(err) => (AppConfig::default(), Some(err)),
        }
    };

    ui::theme::set(&cfg.theme);
    let taskbar_created_msg = tray::register_taskbar_created_message();
    let shutting_down = Arc::new(AtomicBool::new(false));

    let state = RefCell::new(ControllerState {
        config: cfg.clone(),
        tray: None,
        pin_manager: PinManager::new(),
        in_capture: false,
        waiting_capture: false,
        capture_timer_id: 710,
        pending_repeat: false,
        skip_tray_button_up: false,
        update_in_progress: false,
        shutting_down: Arc::clone(&shutting_down),
        taskbar_created_msg,
    });
    let Some(hwnd) = (unsafe { create_controller_window(&state) }) else {
        return;
    };

    // Attach system tray icon, bind pin owner HWND, and register global hotkeys.
    if let Ok(mut st) = state.try_borrow_mut() {
        st.pin_manager.set_owner(hwnd);
        st.tray = TrayIcon::new(hwnd).ok();
    }
    if config_error.is_none() && !cfg.capture_history && ui::history::cleanup_pending() {
        if let Err(err) = ui::history::clear() {
            tray::show_balloon_tip(hwnd, "清除历史记录失败", &err);
        }
    }
    if let Some(err) = config_error {
        tray::show_balloon_tip(hwnd, "暂时使用默认配置", &err);
    }
    if cfg.restore_pins {
        if let Some(Err(e)) = with_controller_state(hwnd, |cell| {
            cell.borrow_mut().pin_manager.restore_session(&cfg)
        }) {
            tray::show_balloon_tip(hwnd, "恢复贴图失败", &e);
        }
    }
    register_hotkeys_with_feedback(hwnd, &cfg);

    if cfg.auto_check_updates && has_update_source(&cfg) {
        spawn_silent_startup_update_check(hwnd, cfg.clone(), shutting_down);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 } {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // Also detach on GetMessage failure or a WM_QUIT from another window.
    unsafe {
        if IsWindow(hwnd).as_bool()
            && GetWindowLongPtrW(hwnd, GWLP_USERDATA) == std::ptr::from_ref(&state) as isize
        {
            let _ = DestroyWindow(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "registers temporary Windows global shortcuts"]
    fn hotkey_failure_restores_previous_bindings() {
        unsafe {
            let window = || {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    HWND::default(),
                    None,
                    GetModuleHandleW(None).unwrap(),
                    None,
                )
                .unwrap()
            };
            let owner = window();
            let blocker = window();
            let config = |a, b, c| AppConfig {
                capture_hotkey: format!("Ctrl+Alt+Shift+F{a}"),
                scroll_hotkey: format!("Ctrl+Alt+Shift+F{b}"),
                pin_hotkey: format!("Ctrl+Alt+Shift+F{c}"),
                ..Default::default()
            };
            let old = config(13, 14, 15);
            let occupied = config(16, 17, 18);
            tray::register_app_hotkeys(owner, &old).unwrap();
            tray::register_app_hotkeys(blocker, &occupied).unwrap();
            assert!(replace_hotkeys(owner, &old, &occupied, || panic!(
                "must not persist a conflict"
            ))
            .is_err());
            tray::unregister_app_hotkeys(blocker);
            assert!(tray::register_app_hotkeys(blocker, &old).is_err());
            tray::unregister_app_hotkeys(blocker);
            assert!(replace_hotkeys(owner, &old, &occupied, || Err("disk full".into())).is_err());
            tray::register_app_hotkeys(blocker, &occupied).unwrap();
            tray::unregister_app_hotkeys(blocker);
            assert!(tray::register_app_hotkeys(blocker, &old).is_err());
            tray::unregister_app_hotkeys(blocker);
            tray::unregister_app_hotkeys(owner);
            DestroyWindow(blocker).unwrap();
            DestroyWindow(owner).unwrap();
        }
    }

    use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE, WM_TIMER};

    thread_local! {
        static REQUESTS: RefCell<Option<Vec<bool>>> = const { RefCell::new(None) };
    }

    pub(super) fn record_capture_request(repeat: bool) -> bool {
        REQUESTS.with_borrow_mut(|requests| {
            if let Some(list) = requests {
                list.push(repeat);
                true
            } else {
                false
            }
        })
    }

    fn timer_state() -> RefCell<ControllerState> {
        RefCell::new(ControllerState {
            config: AppConfig { capture_delay_secs: 3, ..Default::default() },
            tray: None,
            pin_manager: PinManager::new(),
            in_capture: false,
            waiting_capture: false,
            capture_timer_id: 710,
            pending_repeat: false,
            skip_tray_button_up: false,
            update_in_progress: false,
            shutting_down: Arc::new(AtomicBool::new(false)),
            taskbar_created_msg: 0,
        })
    }

    #[test]
    fn controller_exit_keeps_state_until_outer_dispatch_returns() {
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_QUIT};
        let state = timer_state();
        let shutdown = state.borrow().shutting_down.clone();
        unsafe {
            let hwnd = create_controller_window(&state).unwrap();
            SendMessageW(hwnd, WM_COMMAND, WPARAM(IDM_EXIT as usize), LPARAM(0));
            assert!(!IsWindow(hwnd).as_bool());
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool());
        }
        assert!(shutdown.load(Ordering::Acquire));
        assert_eq!(Arc::strong_count(&shutdown), 2, "controller state released too early");
        drop(state);
        assert_eq!(Arc::strong_count(&shutdown), 1);
    }

    fn with_timer(test: impl FnOnce(HWND, &RefCell<ControllerState>)) {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0,
                HWND::default(), None, GetModuleHandleW(None).unwrap(), None,
            ).unwrap()
        };
        let cell = timer_state();
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, &cell as *const _ as isize); }
        REQUESTS.set(Some(Vec::new()));
        overlay::set_last_region_for_test(Some(types::RectI::new(0, 0, 10, 10)));
        test(hwnd, &cell);
        overlay::set_last_region_for_test(None);
        REQUESTS.set(None);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DestroyWindow(hwnd).unwrap();
        }
    }

    fn dispatch(hwnd: HWND, message: u32, id: usize) {
        unsafe { controller_wnd_proc(hwnd, message, WPARAM(id), LPARAM(0)); }
    }

    fn check_requests(expected: &[bool]) {
        REQUESTS.with_borrow(|requests| assert_eq!(requests.as_deref().unwrap(), expected));
    }

    #[test]
    fn repeated_capture_shortcut_cancels_pending_timer() {
        with_timer(|hwnd, cell| {
            dispatch(hwnd, WM_COMMAND, IDM_CAPTURE as usize);
            assert!(cell.borrow().waiting_capture);
            let cancelled = cell.borrow().capture_timer_id;
            dispatch(hwnd, WM_HOTKEY, HOTKEY_ID_CAPTURE as usize);
            assert!(!cell.borrow().waiting_capture);
            assert!(!cell.borrow().in_capture);
            dispatch(hwnd, WM_TIMER, cancelled);
            check_requests(&[]);
        });
    }

    #[test]
    fn trigger_repeat_capture_sets_repeat_intent_before_scheduling() {
        with_timer(|hwnd, cell| {
            dispatch(hwnd, WM_COMMAND, IDM_REPEAT as usize);
            assert!(cell.borrow().waiting_capture);
            assert!(cell.borrow().pending_repeat);
            trigger_capture(hwnd, cell);
            assert!(!cell.borrow().waiting_capture);
            assert!(!cell.borrow().pending_repeat);
            check_requests(&[]);
        });
    }

    #[test]
    fn tray_timer_old_message_cannot_consume_rearmed_capture() {
        with_timer(|hwnd, cell| {
            trigger_capture(hwnd, cell);
            let old = cell.borrow().capture_timer_id;
            trigger_capture(hwnd, cell);
            trigger_repeat_capture(hwnd, cell);
            let new = cell.borrow().capture_timer_id;
            dispatch(hwnd, WM_TIMER, old);
            assert!(cell.borrow().waiting_capture);
            check_requests(&[]);
            dispatch(hwnd, WM_TIMER, new);
            check_requests(&[true]);
        });
    }

    #[test]
    fn tray_timer_busy_repeat_cannot_change_next_capture() {
        with_timer(|hwnd, cell| {
            cell.borrow_mut().in_capture = true;
            trigger_repeat_capture(hwnd, cell);
            cell.borrow_mut().in_capture = false;
            trigger_capture(hwnd, cell);
            let id = cell.borrow().capture_timer_id;
            dispatch(hwnd, WM_TIMER, id);
            check_requests(&[false]);
        });
    }

    #[test]
    fn tray_click_opens_settings_once_without_starting_or_cancelling_capture() {
        use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;
        with_timer(|hwnd, cell| {
            let notify = |event: u32| unsafe {
                controller_wnd_proc(hwnd, WM_TRAY_ICON, WPARAM(1), LPARAM(event as isize));
            };
            let next_command = || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, hwnd, WM_COMMAND, WM_COMMAND, PM_REMOVE)
                    .as_bool()
                    .then_some(msg.wParam.0)
            };
            for event in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP] {
                notify(event);
            }
            assert_eq!(next_command(), Some(tray::IDM_SETTINGS as usize));
            assert_eq!(next_command(), None);
            assert!(!cell.borrow().waiting_capture);

            dispatch(hwnd, WM_COMMAND, IDM_CAPTURE as usize);
            notify(WM_LBUTTONDOWN);
            notify(WM_LBUTTONUP);
            assert!(cell.borrow().waiting_capture);
            assert_eq!(next_command(), Some(tray::IDM_SETTINGS as usize));
            dispatch(hwnd, WM_HOTKEY, HOTKEY_ID_CAPTURE as usize);
            assert!(!cell.borrow().waiting_capture);

            cell.borrow_mut().config.capture_delay_secs = 0;
            notify(WM_LBUTTONDOWN);
            notify(WM_LBUTTONUP);
            assert_eq!(next_command(), Some(tray::IDM_SETTINGS as usize));
            check_requests(&[]);
            dispatch(hwnd, WM_HOTKEY, HOTKEY_ID_CAPTURE as usize);
            check_requests(&[false]);
        });
    }

    #[test]
    fn tray_repeat_without_history_does_not_replace_normal_timer() {
        with_timer(|hwnd, cell| {
            overlay::set_last_region_for_test(None);
            dispatch(hwnd, WM_COMMAND, IDM_REPEAT as usize);
            assert!(!cell.borrow().waiting_capture);
            dispatch(hwnd, WM_COMMAND, IDM_CAPTURE as usize);
            let id = cell.borrow().capture_timer_id;
            dispatch(hwnd, WM_COMMAND, IDM_REPEAT as usize);
            dispatch(hwnd, WM_TIMER, id);
            check_requests(&[false]);
        });
    }

    #[test]
    fn tray_timer_real_expiry_dispatches_queued_repeat_only_once() {
        real_timer_expiry(3, true);
    }

    #[test]
    fn tray_timer_real_five_second_capture() {
        real_timer_expiry(5, false);
    }

    #[test]
    fn tray_timer_real_ten_second_capture() {
        real_timer_expiry(10, false);
    }

    #[test]
    #[ignore = "requires the Windows shell to register and remove test icons"]
    fn stress_tray_icon_lifecycle() {
        with_timer(|hwnd, _| {
            crate::stress_tests::measure("tray", 100, || {
                drop(TrayIcon::new(hwnd).unwrap());
            });
        });
    }

    #[test]
    #[ignore = "requires the Windows shell and an interactive desktop for in-memory capture"]
    fn native_tray_delay_opens_and_cancels_real_capture_overlay() {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};
        with_timer(|hwnd, cell| {
            let _tray = TrayIcon::new(hwnd).unwrap();
            let (x, y) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
            overlay::set_last_region_for_test(Some(types::RectI::from_xywh(x + 20, y + 30, 160, 100)));
            for repeat in [false, true] {
                dispatch(hwnd, WM_COMMAND, if repeat { IDM_REPEAT } else { IDM_CAPTURE } as usize);
                let msg = wait_for_timer(hwnd, 3);
                REQUESTS.set(None);
                overlay::CANCEL_ON_OPEN.set(true);
                dispatch(hwnd, msg.message, msg.wParam.0);
                let expected = repeat.then(|| types::RectI::from_xywh(20, 30, 160, 100));
                assert_eq!(overlay::OPENED_SELECTION.take(), Some(expected));
                let state = cell.borrow();
                assert!(!state.in_capture && !state.waiting_capture && !state.pending_repeat);
            }
        });
    }

    fn wait_for_timer(hwnd: HWND, delay: u32) -> MSG {
        let start = std::time::Instant::now();
        let mut msg = MSG::default();
        while !unsafe { PeekMessageW(&mut msg, hwnd, WM_TIMER, WM_TIMER, PM_REMOVE) }.as_bool() {
            assert!(start.elapsed() < Duration::from_secs(u64::from(delay) + 4), "timer never fired");
            thread::sleep(Duration::from_millis(10));
        }
        msg
    }

    fn real_timer_expiry(delay: u32, repeat: bool) {
        with_timer(|hwnd, cell| {
            cell.borrow_mut().config.capture_delay_secs = delay;
            let start = std::time::Instant::now();
            dispatch(hwnd, WM_COMMAND, IDM_CAPTURE as usize);
            if repeat {
                dispatch(hwnd, WM_COMMAND, IDM_REPEAT as usize);
            }
            assert_eq!(cell.borrow().pending_repeat, repeat);
            check_requests(&[]);
            let msg = wait_for_timer(hwnd, delay);
            assert!(start.elapsed() >= Duration::from_millis(u64::from(delay) * 1000 - 100));
            dispatch(hwnd, msg.message, msg.wParam.0);
            assert!(!cell.borrow().waiting_capture);
            assert!(!cell.borrow().pending_repeat);
            check_requests(&[repeat]);
            dispatch(hwnd, msg.message, msg.wParam.0);
            check_requests(&[repeat]);
        });
    }

    #[test]
    fn truncate_release_notes_handles_empty_short_and_multibyte_text() {
        assert_eq!(truncate_release_notes("   ", 10), "");
        assert_eq!(truncate_release_notes("Hello", 10), "Hello");
        assert_eq!(truncate_release_notes("1234567890", 10), "1234567890");
        assert_eq!(truncate_release_notes("12345678901", 10), "1234567890...");
        assert_eq!(
            truncate_release_notes("新增自动更新功能与性能优化", 6),
            "新增自动更新..."
        );
    }

    #[test]
    fn format_release_notes_for_dialog_strips_markdown_and_download_section() {
        let raw = r#"### 更新内容

- **逐屏 HDR 校正**：读取 `SDRWhiteLevel` 动态适配亮度
- *滚动长截图*：接入 __DXGI__ 采集通道

```powershell
Write-Host "should be ignored"
```


- 同步优化自动更新提示体验

---

## 下载与完整性校验

- **Windows 64 位单文件免安装版**：`AureSnap.exe`
- **SHA-256 校验值**：`474466d01ccb586feade450b022e68e9175b99d36c53b41979d8354f7257dfb9`

```powershell
(Get-FileHash .\AureSnap.exe -Algorithm SHA256).Hash.ToLower()
```
"#;
        let formatted = format_release_notes_for_dialog(raw, 400);
        assert_eq!(
            formatted,
            "• 逐屏 HDR 校正：读取 SDRWhiteLevel 动态适配亮度\n\
• *滚动长截图*：接入 DXGI 采集通道\n\n\
• 同步优化自动更新提示体验"
        );
        assert!(!formatted.contains('#'));
        assert!(!formatted.contains("**"));
        assert!(!formatted.contains("__"));
        assert!(!formatted.contains('`'));
        assert!(!formatted.contains("---"));
        assert!(!formatted.contains("下载与完整性校验"));
        assert!(!formatted.contains("Get-FileHash"));
        assert!(!formatted.contains("should be ignored"));
    }

    #[test]
    fn format_release_notes_for_dialog_truncates_at_line_boundary() {
        let raw = "### 更新说明\n- 第一条更新内容\n- 第二条更新内容\n- 第三条更新内容\n";
        let formatted = format_release_notes_for_dialog(raw, 18);
        assert_eq!(formatted, "• 第一条更新内容\n...");
    }

    #[test]
    fn format_update_available_prompt_includes_versions_and_notes() {
        let info = UpdateInfo {
            version: "1.1.0".to_string(),
            notes: "### 更新内容\n\n- **修复**若干 `HDR` 问题\n\n---\n\n## 下载与完整性校验\n`hash`"
                .to_string(),
            download_url: "https://example.com/AureSnap.exe".to_string(),
            sha256_url: None,
            sha256_hex: None,
            html_url: "https://example.com/releases/v1.1.0".to_string(),
        };
        let prompt = format_update_available_prompt(&info, "1.0.0");
        assert!(prompt.contains("v1.1.0"));
        assert!(prompt.contains("v1.0.0"));
        assert!(prompt.contains("更新内容：\n• 修复若干 HDR 问题"));
        assert!(!prompt.contains("**"));
        assert!(!prompt.contains('`'));
        assert!(!prompt.contains("下载与完整性校验"));
        assert!(prompt.contains("是否立即下载并自动更新重启？"));
    }

    #[test]
    fn has_update_source_checks_repo_or_manifest_url() {
        let mut cfg = AppConfig::default();
        cfg.update_repo.clear();
        cfg.update_manifest_url.clear();
        assert!(!has_update_source(&cfg));
        cfg.update_repo = "  ".to_string();
        assert!(!has_update_source(&cfg));
        cfg.update_repo = "owner/jietu".to_string();
        assert!(has_update_source(&cfg));
        cfg.update_repo.clear();
        cfg.update_manifest_url = "https://example.com/latest.json".to_string();
        assert!(has_update_source(&cfg));
    }
}
