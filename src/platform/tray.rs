//! System tray icon, global hotkeys, Windows autostart, balloon notifications, and Save As dialog.

#[cfg(test)]
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, ERROR_FILE_NOT_FOUND, HINSTANCE, HWND, LPARAM, POINT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_EXPLORER, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    GetSystemMetrics, LoadImageW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow,
    TrackPopupMenu, HICON, ICONINFO, IMAGE_ICON, LR_DEFAULTCOLOR, MF_CHECKED, MF_SEPARATOR,
    MF_GRAYED, MF_STRING, MF_UNCHECKED, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WM_NULL,
};

use crate::config::{parse_hotkey, AppConfig};
use crate::types::CapturedImage;

/// Custom window message sent by the system tray icon.
pub const WM_TRAY_ICON: u32 = 0x8000 + 101;

/// Global hotkey ID for starting a screen capture.
pub const HOTKEY_ID_CAPTURE: i32 = 1;
/// Global hotkey ID for pinning the clipboard image/text.
pub const HOTKEY_ID_PIN: i32 = 2;
/// Global hotkey ID for starting a scrolling long-screenshot capture.
pub const HOTKEY_ID_SCROLL: i32 = 3;

/// Tray context menu command IDs.
pub const IDM_REPEAT: u32 = 1014;
pub const IDM_CAPTURE: u32 = 1001;
pub const IDM_PIN_CLIPBOARD: u32 = 1002;
pub const IDM_DISABLE_CLICKTHROUGH: u32 = 1003;
pub const IDM_CLOSE_ALL_PINS: u32 = 1004;
pub const IDM_OPEN_CONFIG: u32 = 1005;
pub const IDM_EXIT: u32 = 1006;
pub const IDM_AUTOSTART: u32 = 1007;
pub const IDM_RELOAD_CONFIG: u32 = 1008;
pub const IDM_SCROLL_CAPTURE: u32 = 1009;
pub const IDM_CHECK_UPDATE: u32 = 1010;
pub const IDM_HISTORY: u32 = 1013;
pub const IDM_SETTINGS: u32 = 1012;
pub const IDM_HOTKEY_SETTINGS: u32 = 1011;

const TRAY_ICON_UID: u32 = 1;
pub(crate) const EMBEDDED_APP_ICON_ID: usize = 1;
const RUN_REG_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_REG_VALUE_NAME: PCWSTR = w!("HGPrism");

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lpSystemTime: *mut SYSTEMTIME);
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Manages a Windows notification area (system tray) icon and its owned `HICON`.
pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
}

impl TrayIcon {
    /// Loads the embedded multi-resolution application icon (falling back to our procedural
    /// modern squircle icon) and registers it in the Windows system tray for `hwnd`.
    pub fn new(hwnd: HWND) -> Result<Self, String> {
        let icon = load_embedded_tray_icon().or_else(|_| create_procedural_tray_icon())?;

        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = icon;

        copy_str_to_utf16_buf("HG Prism - 极速截图·贴图·OCR·翻译", &mut nid.szTip);

        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        if !ok.as_bool() {
            let _ = unsafe { DestroyIcon(icon) };
            return Err("Shell_NotifyIconW(NIM_ADD) failed".to_string());
        }

        Ok(Self { hwnd, icon })
    }

    /// Displays the tray context menu at the current cursor position.
    pub fn show_context_menu(&self, hwnd: HWND) {
        show_tray_context_menu(hwnd);
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = TRAY_ICON_UID;
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if !self.icon.is_invalid() {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

/// Copies a UTF-8 string into a fixed-size UTF-16 buffer, always leaving a terminating NUL.
fn copy_str_to_utf16_buf(text: &str, dst: &mut [u16]) {
    if dst.is_empty() {
        return;
    }
    dst.fill(0);
    let max_units = dst.len() - 1;
    let mut written = 0usize;
    for unit in text.encode_utf16() {
        if written >= max_units {
            break;
        }
        dst[written] = unit;
        written += 1;
    }
    // Avoid leaving an unpaired high surrogate at the end of a truncated buffer.
    if written > 0 && (0xD800..=0xDBFF).contains(&dst[written - 1]) {
        dst[written - 1] = 0;
    }
}

/// Loads embedded icon resource ID `1` at the system small-icon DPI metrics.
fn load_embedded_tray_icon() -> Result<HICON, String> {
    unsafe {
        let hmodule =
            GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let hinstance: HINSTANCE = hmodule.into();
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);

        let handle = LoadImageW(
            hinstance,
            PCWSTR(EMBEDDED_APP_ICON_ID as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        )
        .map_err(|e| format!("LoadImageW(resource icon #1) failed: {e}"))?;

        if handle.is_invalid() || handle.0.is_null() {
            return Err("LoadImageW returned null icon handle".to_string());
        }
        Ok(HICON(handle.0))
    }
}

/// Displays the Chinese tray context menu at the current cursor position with an explicit
/// autostart check state and dynamic hotkey labels from `config`.
pub fn show_tray_context_menu_with_config(
    hwnd: HWND,
    autostart_checked: bool,
    config: &AppConfig,
    can_repeat: bool,
) {
    let capture_label = if matches!(config.capture_delay_secs, 3 | 5 | 10) {
        to_wide_null(&format!(
            "延迟 {} 秒截图（{}，再按取消）", config.capture_delay_secs, config.capture_hotkey
        ))
    } else {
        to_wide_null(&format!("截图 ({})", config.capture_hotkey))
    };
    let scroll_label = to_wide_null(&format!("滚动长截图 ({})", config.scroll_hotkey));
    let pin_label = to_wide_null(&format!("剪贴板贴图 ({})", config.pin_hotkey));
    let check_update_label = to_wide_null(&check_update_menu_label());

    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };

        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_CAPTURE as usize,
            PCWSTR(capture_label.as_ptr()),
        );
        let repeat_flags = MF_STRING | if can_repeat { windows::Win32::UI::WindowsAndMessaging::MF_ENABLED } else { MF_GRAYED };
        let _ = AppendMenuW(
            hmenu,
            repeat_flags,
            IDM_REPEAT as usize,
            w!("重复上次截图区域"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_SCROLL_CAPTURE as usize,
            PCWSTR(scroll_label.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_STRING, IDM_HISTORY as usize, w!("截图历史…"));
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_CLIPBOARD as usize,
            PCWSTR(pin_label.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_DISABLE_CLICKTHROUGH as usize,
            w!("恢复所有贴图鼠标穿透"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_CLOSE_ALL_PINS as usize,
            w!("关闭全部贴图"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let autostart_flags = MF_STRING
            | if autostart_checked {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            hmenu,
            autostart_flags,
            IDM_AUTOSTART as usize,
            w!("开机自动启动"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_SETTINGS as usize,
            w!("设置中心..."),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_HOTKEY_SETTINGS as usize,
            w!("快捷键设置..."),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_OPEN_CONFIG as usize,
            w!("打开配置文件"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_RELOAD_CONFIG as usize,
            w!("重新加载配置"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_CHECK_UPDATE as usize,
            PCWSTR(check_update_label.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_STRING, IDM_EXIT as usize, w!("退出"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Displays the Chinese tray context menu at the current cursor position with an explicit
/// autostart check state, using default hotkey labels.
pub fn show_tray_context_menu_with_state(hwnd: HWND, autostart_checked: bool) {
    show_tray_context_menu_with_config(hwnd, autostart_checked, &AppConfig::default(), false);
}

/// Formats the tray menu label for checking application updates using the package version.
fn check_update_menu_label() -> String {
    format!("检查更新 (v{})", env!("CARGO_PKG_VERSION"))
}

/// Displays the Chinese tray context menu at the current cursor position, querying the
/// current Windows autostart registry state automatically.
pub fn show_tray_context_menu(hwnd: HWND) {
    show_tray_context_menu_with_config(hwnd, is_autostart_enabled(), &AppConfig::default(), false);
}

/// Returns `true` if `HGPrism` is registered under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let _guard = RegKeyGuard(hkey);

        let mut reg_type = REG_VALUE_TYPE::default();
        let mut cb_data: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            RUN_REG_VALUE_NAME,
            None,
            Some(&mut reg_type),
            None,
            Some(&mut cb_data),
        );
        status.is_ok() && reg_type == REG_SZ && cb_data > size_of::<u16>() as u32
    }
}

/// Enables or disables Windows login autostart for the current executable in
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_autostart_enabled(enable: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let open_err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if open_err.is_err() {
            return Err(format!("failed to open Run registry key: {open_err:?}"));
        }
        let _guard = RegKeyGuard(hkey);

        if enable {
            let exe_path = std::env::current_exe()
                .map_err(|e| format!("failed to resolve current executable path: {e}"))?;
            let command = format!("\"{}\"", exe_path.display());
            let utf16: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_slice = std::slice::from_raw_parts(
                utf16.as_ptr() as *const u8,
                utf16.len() * size_of::<u16>(),
            );
            let set_err = RegSetValueExW(hkey, RUN_REG_VALUE_NAME, 0, REG_SZ, Some(byte_slice));
            if set_err.is_err() {
                return Err(format!("failed to write autostart registry value: {set_err:?}"));
            }
        } else {
            let del_err = RegDeleteValueW(hkey, RUN_REG_VALUE_NAME);
            if del_err.is_err() && del_err != ERROR_FILE_NOT_FOUND {
                return Err(format!(
                    "failed to delete autostart registry value: {del_err:?}"
                ));
            }
        }
    }

    Ok(())
}

/// Displays a Windows system tray balloon notification (`NIF_INFO`) on the registered tray icon.
pub fn show_balloon_tip(hwnd: HWND, title: &str, message: &str) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_UID;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = if title.contains("冲突") || title.contains("失败") || title.contains("错误")
    {
        NIIF_WARNING
    } else {
        NIIF_INFO
    };

    copy_str_to_utf16_buf(title, &mut nid.szInfoTitle);
    copy_str_to_utf16_buf(message, &mut nid.szInfo);

    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// Registers and returns the Windows `"TaskbarCreated"` broadcast message ID so the controller
/// window can automatically recreate its tray icon if `explorer.exe` restarts.
pub fn register_taskbar_created_message() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let out = qx.max(0.0).hypot(qy.max(0.0)) - r;
    let inside = qx.max(qy).min(0.0);
    out + inside
}

/// Evaluates the modern "HG" monogram icon design at normalized coordinates `(u, v)` in `[0, 1]`.
/// Matches `assets/jietu.ico`: deep obsidian-to-midnight-indigo rounded squircle
/// (`#090D1A` -> `#171F3A` -> `#0D253F`) with a glowing cyan-indigo rim highlight
/// (`#818CF8` -> `#38BDF8`), subtle corner viewfinder ticks, bold luminous white `H`,
/// and vivid electric cyan `G`.
fn sample_modern_icon(u: f32, v: f32, size: u32) -> [f32; 4] {
    let px = u - 0.5;
    let py = v - 0.5;
    let aa = (0.50 / size as f32).max(0.0020);
    let is_small = size <= 16;
    let is_med = size <= 32;

    // 1. Outer rounded squircle badge
    let d_badge = sd_rounded_box(px, py, 0.462, 0.462, 0.212);
    let badge_alpha = 1.0 - smoothstep(-aa, aa, d_badge);
    if badge_alpha <= 0.0001 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // 2. Deep obsidian -> midnight indigo -> deep ocean slate background gradient
    let t = (0.54 * u + 0.46 * v).clamp(0.0, 1.0);
    let (mut r, mut g, mut b) = if t < 0.52 {
        let k = t / 0.52;
        (
            lerp(9.0 / 255.0, 23.0 / 255.0, k),
            lerp(13.0 / 255.0, 31.0 / 255.0, k),
            lerp(26.0 / 255.0, 58.0 / 255.0, k),
        )
    } else {
        let k = (t - 0.52) / 0.48;
        (
            lerp(23.0 / 255.0, 13.0 / 255.0, k),
            lerp(31.0 / 255.0, 37.0 / 255.0, k),
            lerp(58.0 / 255.0, 63.0 / 255.0, k),
        )
    };

    // Subtle ambient depth glows (indigo behind H, electric cyan behind G)
    let d_glow_h = (px + 0.19).hypot(py + 0.05);
    let glow_h = (-(d_glow_h * d_glow_h) / 0.11).exp() * 0.15;
    r = (r + 0.45 * glow_h).min(1.0);
    g = (g + 0.50 * glow_h).min(1.0);
    b = (b + 0.98 * glow_h).min(1.0);

    let d_glow_g = (px - 0.19).hypot(py - 0.03);
    let glow_g = (-(d_glow_g * d_glow_g) / 0.105).exp() * 0.22;
    r = (r + 0.08 * glow_g).min(1.0);
    g = (g + 0.78 * glow_g).min(1.0);
    b = (b + 0.96 * glow_g).min(1.0);

    let mut blend = |cr: f32, cg: f32, cb: f32, ca: f32| {
        let ca = ca.clamp(0.0, 1.0);
        r = lerp(r, cr, ca);
        g = lerp(g, cg, ca);
        b = lerp(b, cb, ca);
    };

    // 3. Crisp glowing cyan-indigo rim highlight (#818CF8 -> #38BDF8)
    let rim_width = if is_small {
        0.048
    } else if is_med {
        0.032
    } else {
        0.025
    };
    let rim_band = (1.0 - smoothstep(-aa * 0.3, aa * 0.8, d_badge))
        * smoothstep(-rim_width - aa, -rim_width + aa, d_badge);
    let rim_t = (0.55 * u + 0.45 * v).clamp(0.0, 1.0);
    let rim_r = lerp(129.0 / 255.0, 56.0 / 255.0, rim_t);
    let rim_g = lerp(140.0 / 255.0, 189.0 / 255.0, rim_t);
    let rim_b = 248.0 / 255.0;
    let diag_light = (u + v - 1.0).abs();
    let rim_alpha = rim_band * lerp(0.32, 0.82, diag_light);
    blend(rim_r, rim_g, rim_b, rim_alpha);

    // 4. Subtle modern corner viewfinder ticks (top-right & bottom-left)
    if !is_small {
        let tick_outer = 0.370;
        let tick_arm = 0.082;
        let tick_thick = if is_med { 0.020 } else { 0.017 };
        let tick_r = tick_thick * 0.42;

        let tr_h = sd_rounded_box(
            px - (tick_outer - tick_arm * 0.5),
            py - (-tick_outer + tick_thick * 0.5),
            tick_arm * 0.5,
            tick_thick * 0.5,
            tick_r,
        );
        let tr_v = sd_rounded_box(
            px - (tick_outer - tick_thick * 0.5),
            py - (-tick_outer + tick_arm * 0.5),
            tick_thick * 0.5,
            tick_arm * 0.5,
            tick_r,
        );
        let tr_a = (1.0 - smoothstep(-aa * 0.85, aa * 0.85, tr_h.min(tr_v))) * 0.62;
        blend(56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0, tr_a);

        let bl_h = sd_rounded_box(
            px - (-tick_outer + tick_arm * 0.5),
            py - (tick_outer - tick_thick * 0.5),
            tick_arm * 0.5,
            tick_thick * 0.5,
            tick_r,
        );
        let bl_v = sd_rounded_box(
            px - (-tick_outer + tick_thick * 0.5),
            py - (tick_outer - tick_arm * 0.5),
            tick_thick * 0.5,
            tick_arm * 0.5,
            tick_r,
        );
        let bl_a = (1.0 - smoothstep(-aa * 0.85, aa * 0.85, bl_h.min(bl_v))) * 0.50;
        blend(129.0 / 255.0, 140.0 / 255.0, 248.0 / 255.0, bl_a);
    }

    // 5. Bold Modern Geometric "HG" Monogram
    let hh = if is_small { 0.258 } else { 0.238 };
    let sw = if is_small {
        0.090
    } else if is_med {
        0.084
    } else {
        0.080
    };
    let cr = if is_small { 0.011 } else { 0.012 };

    // Letter "H" (Left half)
    let hx0 = if is_small { -0.365 } else { -0.352 };
    let hx1 = if is_small { -0.048 } else { -0.052 };
    let h_bar_y = -0.004;
    let h_bar_h = sw * 0.88;

    let sdf_h = |x: f32, y: f32| -> f32 {
        let d_left = sd_rounded_box(x - (hx0 + sw * 0.5), y, sw * 0.5, hh, cr);
        let d_right = sd_rounded_box(x - (hx1 - sw * 0.5), y, sw * 0.5, hh, cr);
        let bar_cx = 0.5 * (hx0 + hx1);
        let bar_hw = 0.5 * (hx1 - hx0) - sw * 0.35;
        let d_bar = sd_rounded_box(x - bar_cx, y - h_bar_y, bar_hw, h_bar_h * 0.5, cr * 0.7);
        d_left.min(d_right).min(d_bar)
    };

    // Letter "G" (Right half)
    let gx0 = if is_small { 0.032 } else { 0.034 };
    let gx1 = if is_small { 0.368 } else { 0.356 };
    let gcx = 0.5 * (gx0 + gx1);
    let ghw = 0.5 * (gx1 - gx0);
    let g_outer_r = if is_small { 0.122 } else { 0.128 };
    let g_inner_r = (g_outer_r - sw).max(0.036);

    let cut_top = if is_small { -0.142 } else { -0.122 };
    let cut_bot = 0.018;
    let cut_left = gcx + 0.020;
    let cut_right = gx1 + 0.08;
    let cut_cx = 0.5 * (cut_left + cut_right);
    let cut_cy = 0.5 * (cut_top + cut_bot);
    let cut_hw = 0.5 * (cut_right - cut_left);
    let cut_hh = 0.5 * (cut_bot - cut_top);

    let gbar_y = 0.016;
    let gbar_h = sw * 0.86;
    let gbar_left = gcx - 0.012;
    let gbar_right = gx1;
    let gbar_cx = 0.5 * (gbar_left + gbar_right);
    let gbar_hw = 0.5 * (gbar_right - gbar_left);

    let sdf_g = |x: f32, y: f32| -> f32 {
        let d_outer = sd_rounded_box(x - gcx, y, ghw, hh, g_outer_r);
        let d_inner = sd_rounded_box(x - gcx, y, ghw - sw, hh - sw, g_inner_r);
        let d_ring = d_outer.max(-d_inner);
        let d_cut = sd_rounded_box(x - cut_cx, y - cut_cy, cut_hw, cut_hh, 0.008);
        let d_arc = d_ring.max(-d_cut);
        let d_bar = sd_rounded_box(x - gbar_cx, y - gbar_y, gbar_hw, gbar_h * 0.5, cr);
        d_arc.min(d_bar)
    };

    // Soft drop shadow under HG letters
    let d_shadow = sdf_h(px, py - 0.016).min(sdf_g(px, py - 0.016));
    let shadow_a = (1.0 - smoothstep(-0.012, 0.028, d_shadow)) * 0.42;
    blend(0.01, 0.03, 0.08, shadow_a);

    // Subtle luminous cyan bloom around G
    let d_g = sdf_g(px, py);
    let g_glow_a = (-d_g.max(0.0) * 14.0).exp() * if is_small { 0.12 } else { 0.20 };
    blend(34.0 / 255.0, 211.0 / 255.0, 238.0 / 255.0, g_glow_a);

    // Fill "H": crisp luminous white (#F8FAFC) with subtle vertical sheen
    let d_h = sdf_h(px, py);
    let h_alpha = 1.0 - smoothstep(-aa * 0.85, aa * 0.85, d_h);
    let ht = ((py + hh) / (2.0 * hh)).clamp(0.0, 1.0);
    blend(
        lerp(1.0, 232.0 / 255.0, ht),
        lerp(1.0, 240.0 / 255.0, ht),
        lerp(1.0, 250.0 / 255.0, ht),
        h_alpha,
    );

    // Fill "G": vivid electric cyan (#22D3EE -> #38BDF8) gradient
    let g_alpha = 1.0 - smoothstep(-aa * 0.85, aa * 0.85, d_g);
    let gt = (0.45 * ((px - gx0) / (gx1 - gx0)) + 0.55 * ((py + hh) / (2.0 * hh))).clamp(0.0, 1.0);
    blend(
        lerp(50.0 / 255.0, 56.0 / 255.0, gt),
        lerp(228.0 / 255.0, 189.0 / 255.0, gt),
        lerp(246.0 / 255.0, 250.0 / 255.0, gt),
        g_alpha,
    );

    [r, g, b, badge_alpha]
}

/// Generates a 4x-supersampled crisp 32x32 BGRA pixel buffer matching `assets/jietu.ico`.
fn render_tray_icon_pixels() -> Vec<u8> {
    const SIZE: u32 = 32;
    const SS: u32 = 4;
    let inv_n = 1.0 / (SS * SS) as f32;
    let mut bgra = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut pr = 0.0f32;
            let mut pg = 0.0f32;
            let mut pb = 0.0f32;
            let mut pa = 0.0f32;

            for sy in 0..SS {
                for sx in 0..SS {
                    let u = (x as f32 + (sx as f32 + 0.5) / SS as f32) / SIZE as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / SS as f32) / SIZE as f32;
                    let [r, g, b, a] = sample_modern_icon(u, v, SIZE);
                    pr += r * a;
                    pg += g * a;
                    pb += b * a;
                    pa += a;
                }
            }

            pa *= inv_n;
            let (r, g, b) = if pa > 1e-5 {
                (
                    (pr * inv_n / pa).clamp(0.0, 1.0),
                    (pg * inv_n / pa).clamp(0.0, 1.0),
                    (pb * inv_n / pa).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };

            let idx = ((y * SIZE + x) * 4) as usize;
            bgra[idx] = (b * 255.0).round() as u8;
            bgra[idx + 1] = (g * 255.0).round() as u8;
            bgra[idx + 2] = (r * 255.0).round() as u8;
            bgra[idx + 3] = (pa.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    bgra
}

fn create_procedural_tray_icon() -> Result<HICON, String> {
    const SIZE: i32 = 32;
    let pixels = render_tray_icon_pixels();

    unsafe {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbm_color: HBITMAP =
            CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection for tray icon failed: {e}"))?;
        if bits.is_null() {
            let _ = DeleteObject(hbm_color);
            return Err("CreateDIBSection returned null pixel buffer".to_string());
        }
        ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());

        let mask_bytes = vec![0u8; (SIZE as usize / 8) * (SIZE as usize)];
        let hbm_mask: HBITMAP =
            CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bytes.as_ptr() as *const _));
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_color);
            return Err("CreateBitmap for tray icon mask failed".to_string());
        }

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon_res = CreateIconIndirect(&icon_info);

        let _ = DeleteObject(hbm_color);
        let _ = DeleteObject(hbm_mask);

        icon_res.map_err(|e| format!("CreateIconIndirect failed: {e}"))
    }
}

/// Registers the configured capture, scroll-capture, and pin global hotkeys for `hwnd`.
/// Attempts every hotkey independently so a single conflict does not prevent the other
/// hotkeys from registering, returning an aggregated error message if any fail.
pub fn register_app_hotkeys(hwnd: HWND, config: &AppConfig) -> Result<(), String> {
    let specs = [
        (HOTKEY_ID_CAPTURE, "截图", config.capture_hotkey.as_str()),
        (
            HOTKEY_ID_SCROLL,
            "滚动长截图",
            config.scroll_hotkey.as_str(),
        ),
        (HOTKEY_ID_PIN, "贴图", config.pin_hotkey.as_str()),
    ];

    let mut errors = Vec::new();
    for (id, label, spec) in specs {
        let Some((mods, vk)) = parse_hotkey(spec) else {
            errors.push(format!("{label}热键无效 ({spec:?})"));
            continue;
        };

        unsafe {
            if let Err(e) = RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT.0), vk) {
                errors.push(format!("{label}热键 {spec} 注册失败: {e}"));
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

/// Unregisters the application's global hotkeys from `hwnd`.
pub fn unregister_app_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_CAPTURE);
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_SCROLL);
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_PIN);
    }
}

pub(crate) fn default_save_stem() -> String {
    let mut st = SYSTEMTIME::default();
    unsafe {
        GetLocalTime(&mut st);
    }
    format!(
        "HGPrism_{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

fn is_jpeg_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg")
}

pub fn auto_save(hwnd: HWND, img: &CapturedImage, cfg: &AppConfig) {
    if cfg.auto_save {
        if let Err(err) = save_copy(img, cfg) {
            show_balloon_tip(hwnd, "自动保存失败", &err);
        }
    }
}

fn save_copy(img: &CapturedImage, cfg: &AppConfig) -> Result<PathBuf, String> {
    let dir = Path::new(&cfg.save_directory);
    if !dir.is_absolute() || !dir.is_dir() {
        return Err("请在设置中心选择可用的保存文件夹".into());
    }
    let ext = if is_jpeg_ext(&cfg.default_save_format) { "jpg" } else { "png" };
    let stem = default_save_stem();
    let bytes = if ext == "jpg" {
        img.encode_jpeg(cfg.jpeg_quality)?
    } else {
        img.encode_png()?
    };
    for index in 0u32.. {
        let path = dir.join(format!("{stem}_{index:03}.{ext}"));
        match super::write_atomic(&path, &bytes, false) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("写入图片失败：{e}")),
        }
    }
    unreachable!()
}

/// Opens a native Windows Save File dialog configured for PNG and JPEG images.
/// Returns the selected `PathBuf`, or `None` if the user cancelled.
fn show_save_image_dialog(owner: HWND, default_format: &str) -> Result<Option<PathBuf>, String> {
    let prefer_jpeg = is_jpeg_ext(default_format);
    // Let the native dialog add the current filter's extension before overwrite checks.
    let default_name = default_save_stem();

    let mut file_buf = vec![0u16; 1024];
    let name_utf16: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = name_utf16.len().min(file_buf.len().saturating_sub(1));
    file_buf[..copy_len].copy_from_slice(&name_utf16[..copy_len]);

    let filter: Vec<u16> =
        "PNG 图片 (*.png)\0*.png\0JPEG 图片 (*.jpg;*.jpeg)\0*.jpg;*.jpeg\0所有文件 (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let def_ext: Vec<u16> = if prefer_jpeg { "jpg\0" } else { "png\0" }
        .encode_utf16()
        .collect();

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.nFilterIndex = if prefer_jpeg { 2 } else { 1 };
    ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrDefExt = PCWSTR(def_ext.as_ptr());
    ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if !ok.as_bool() {
        let code = unsafe { windows::Win32::UI::Controls::Dialogs::CommDlgExtendedError() };
        return if code.0 == 0 {
            Ok(None)
        } else {
            Err(format!("无法打开保存窗口（错误码 0x{:X}）", code.0))
        };
    }

    let end = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    if end == 0 {
        return Err("未取得保存路径".into());
    }
    let path_str = String::from_utf16_lossy(&file_buf[..end]);
    Ok(Some(PathBuf::from(path_str)))
}

const SEGMENT_ROWS: u32 = 8192;

fn save_parts(img: &CapturedImage, path: &Path, quality: u8) -> Result<u32, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let stem = path.file_stem().ok_or("无效的文件名")?;
    let count = img.height.div_ceil(SEGMENT_ROWS);
    let mut paths = Vec::new();
    for i in 1..=count {
        let mut name = stem.to_os_string();
        name.push(format!("_{i:03}.{ext}"));
        let part = path.with_file_name(name);
        if part.try_exists().map_err(|e| e.to_string())? {
            return Err(format!("分段文件已存在，请更换名称：{}", part.display()));
        }
        paths.push(part);
    }
    for (i, part) in paths.iter().enumerate() {
        let start = i as u32 * SEGMENT_ROWS;
        let slice = img
            .crop(crate::types::RectI::new(
                0,
                start as i32,
                img.width as i32,
                (start + SEGMENT_ROWS).min(img.height) as i32,
            ))
            .ok_or("图片分段失败")?;
        let bytes = if is_jpeg_ext(ext) {
            slice.encode_jpeg(quality)?
        } else if ext.eq_ignore_ascii_case("png") {
            slice.encode_png()?
        } else {
            return Err("仅支持 PNG、JPG、JPEG 格式".into());
        };
        super::write_atomic(part, &bytes, false)
            .map_err(|e| format!("已保存 {i} 段，写入 {} 失败：{e}", part.display()))?;
    }
    Ok(count)
}

pub fn save_with_retry(owner: HWND, img: &CapturedImage, format: &str, quality: u8) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDRETRY, MB_ICONWARNING, MB_RETRYCANCEL,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        IDCANCEL, IDYES, MB_ICONQUESTION, MB_YESNOCANCEL,
    };
    let split = if img.height > SEGMENT_ROWS {
        let prompt=windows::core::HSTRING::from(format!("图片高 {} 像素，是否分为 {} 张保存？\n是：每段最多 8192 行，文件名依次添加 _001、_002…\n否：保存单张完整图片",img.height,img.height.div_ceil(SEGMENT_ROWS)));
        match unsafe {
            MessageBoxW(
                owner,
                &prompt,
                w!("超长图片保存"),
                MB_YESNOCANCEL | MB_ICONQUESTION,
            )
        } {
            IDCANCEL => return false,
            IDYES => true,
            _ => false,
        }
    } else {
        false
    };
    loop {
        let error = match show_save_image_dialog(owner, format) {
            Ok(Some(path)) if split => match save_parts(img, &path, quality) {
                Ok(n) => {
                    show_balloon_tip(owner, "分段保存完成", &format!("已保存 {n} 张图片"));
                    return true;
                }
                Err(err) => err,
            },
            Ok(Some(path)) => match save_image_to_file(img, &path, quality) {
                Ok(()) => return true,
                Err(err) => err,
            },
            Ok(None) => return false,
            Err(err) => err,
        };
        let message = windows::core::HSTRING::from(format!(
            "{error}\n\n选择“重试”重新选择保存位置，或取消保存。"
        ));
        let choice = unsafe {
            MessageBoxW(owner, &message, w!("保存失败"), MB_RETRYCANCEL | MB_ICONWARNING)
        };
        if choice != IDRETRY {
            return false;
        }
    }
}

/// Reject unsupported extensions before writing any bytes.
pub fn save_image_to_file(
    img: &CapturedImage,
    path: &Path,
    jpeg_quality: u8,
) -> Result<(), String> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let bytes = if is_jpeg_ext(ext) {
        img.encode_jpeg(jpeg_quality)?
    } else if ext.eq_ignore_ascii_case("png") {
        img.encode_png()?
    } else {
        return Err("仅支持 PNG、JPG、JPEG 格式，请检查文件扩展名".into());
    };

    super::atomic_write(path, &bytes)
        .map_err(|e| format!("写入图片失败（{}）：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ColorRgba;

    #[test]
    fn procedural_icon_pixels_have_expected_size_and_content() {
        let pixels = render_tray_icon_pixels();
        assert_eq!(pixels.len(), 32 * 32 * 4);
        // Extreme corner (0,0) outside rounded squircle badge should be transparent.
        assert_eq!(pixels[3], 0);

        // Left-side "H" vertical stem (u ~= 0.19, v ~= 0.50 -> x=6, y=16) should be crisp white.
        let h_stem = (16 * 32 + 6) * 4;
        assert_eq!(pixels[h_stem + 3], 255);
        assert!(
            pixels[h_stem] > 220 && pixels[h_stem + 1] > 220 && pixels[h_stem + 2] > 220,
            "expected white H stem BGRA, got {:?}",
            &pixels[h_stem..h_stem + 4]
        );

        // Right-side "G" left vertical arc (u ~= 0.578, v ~= 0.50 -> x=18, y=16) should be electric cyan.
        let g_arc = (16 * 32 + 18) * 4;
        assert_eq!(pixels[g_arc + 3], 255);
        assert!(
            pixels[g_arc] > 210 && pixels[g_arc + 1] > 180 && pixels[g_arc + 2] < 100,
            "expected electric cyan G stroke BGRA, got {:?}",
            &pixels[g_arc..g_arc + 4]
        );

        // Center gap between H and G (x=15, y=16) should be dark obsidian/indigo background (opaque).
        let gap = (16 * 32 + 15) * 4;
        assert_eq!(pixels[gap + 3], 255);
        assert!(
            pixels[gap + 2] < 60 && pixels[gap + 1] < 90,
            "expected dark background gap between H and G, got {:?}",
            &pixels[gap..gap + 4]
        );
    }

    #[test]
    fn utf16_buffer_copy_null_terminates_and_truncates_safely() {
        let mut buf = [0xFFFFu16; 6];
        copy_str_to_utf16_buf("Jietu 极速截图", &mut buf);
        assert_eq!(buf[5], 0);
        let decoded = String::from_utf16_lossy(&buf[..5]);
        assert_eq!(decoded, "Jietu");

        // Surrogate pair (emoji) must not be split across buffer boundary.
        let mut small = [0xFFFFu16; 3];
        copy_str_to_utf16_buf("A😀B", &mut small);
        assert_eq!(small[2], 0);
        let end = small.iter().position(|&c| c == 0).unwrap();
        assert_eq!(String::from_utf16(&small[..end]).unwrap(), "A");
    }

    #[test]
    fn taskbar_created_message_registers_nonzero_id() {
        let msg = register_taskbar_created_message();
        assert_ne!(msg, 0);
    }

    #[test]
    fn generated_ico_asset_contains_valid_multiresolution_frames() {
        let ico_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("hg_prism.ico");
        let bytes = fs::read(&ico_path).expect("read assets/hg_prism.ico");
        assert!(bytes.len() > 6 + 5 * 16);

        let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
        let icon_type = u16::from_le_bytes([bytes[2], bytes[3]]);
        let count = u16::from_le_bytes([bytes[4], bytes[5]]);
        assert_eq!(reserved, 0);
        assert_eq!(icon_type, 1);
        assert_eq!(count, 5);

        let expected_dims: [u8; 5] = [16, 32, 48, 64, 0]; // 0 == 256
        for (i, &expected_dim) in expected_dims.iter().enumerate() {
            let base = 6 + i * 16;
            assert_eq!(bytes[base], expected_dim);
            assert_eq!(bytes[base + 1], expected_dim);
            let size = u32::from_le_bytes(bytes[base + 8..base + 12].try_into().unwrap()) as usize;
            let offset =
                u32::from_le_bytes(bytes[base + 12..base + 16].try_into().unwrap()) as usize;
            let frame = &bytes[offset..offset + size];

            if expected_dim == 0 {
                // 256x256 frame must be a valid PNG decodable by the `png` crate.
                assert_eq!(&frame[..8], b"\x89PNG\r\n\x1a\n");
                let decoded = CapturedImage::decode_png(frame).expect("decode 256x256 ICO PNG");
                assert_eq!(decoded.width, 256);
                assert_eq!(decoded.height, 256);
                // All 4 corners outside the squircle must be 100% transparent, center opaque.
                let corners = [
                    0,
                    255 * 4,
                    (255 * 256) * 4,
                    (255 * 256 + 255) * 4,
                ];
                for c in corners {
                    assert_eq!(decoded.bgra[c + 3], 0, "corner at byte offset {c} must be transparent");
                }
                let c_idx = (128 * 256 + 128) * 4;
                assert_eq!(decoded.bgra[c_idx + 3], 255);
                // Verify bright brushed-titanium HG monogram pixels in the central region.
                let mut bright_hg_pixels = 0usize;
                for y in 64..192 {
                    for x in 40..216 {
                        let idx = (y * 256 + x) * 4;
                        let lum = decoded.bgra[idx] as u32
                            + decoded.bgra[idx + 1] as u32
                            + decoded.bgra[idx + 2] as u32;
                        if decoded.bgra[idx + 3] == 255 && lum > 540 {
                            bright_hg_pixels += 1;
                        }
                    }
                }
                assert!(
                    bright_hg_pixels > 1000,
                    "expected >1000 bright titanium HG pixels in 256x256 icon, got {bright_hg_pixels}"
                );
            } else {
                // Smaller frames are 32bpp BITMAPINFOHEADER DIBs.
                let hdr_size = u32::from_le_bytes(frame[0..4].try_into().unwrap());
                let w = i32::from_le_bytes(frame[4..8].try_into().unwrap());
                let h = i32::from_le_bytes(frame[8..12].try_into().unwrap());
                let bpp = u16::from_le_bytes(frame[14..16].try_into().unwrap());
                assert_eq!(hdr_size, 40);
                assert_eq!(w, expected_dim as i32);
                assert_eq!(h, (expected_dim as i32) * 2);
                assert_eq!(bpp, 32);
            }
        }
    }

    #[test]
    fn coff_resource_object_contains_icons_and_version_info() {
        let obj_path = env!("JIETU_RES_OBJ");
        let obj = fs::read(obj_path).expect("read generated COFF resource object");
        assert!(obj.len() > 60);

        // COFF Header: AMD64, 1 section, 1 symbol
        let machine = u16::from_le_bytes([obj[0], obj[1]]);
        let num_sections = u16::from_le_bytes([obj[2], obj[3]]);
        let num_symbols = u32::from_le_bytes(obj[12..16].try_into().unwrap());
        assert_eq!(machine, 0x8664);
        assert_eq!(num_sections, 1);
        assert_eq!(num_symbols, 1);

        // Section Header: ".rsrc\0\0\0"
        assert_eq!(&obj[20..28], b".rsrc\0\0\0");
        let raw_size = u32::from_le_bytes(obj[36..40].try_into().unwrap()) as usize;
        let raw_ptr = u32::from_le_bytes(obj[40..44].try_into().unwrap()) as usize;
        let reloc_ptr = u32::from_le_bytes(obj[44..48].try_into().unwrap()) as usize;
        let num_relocs = u16::from_le_bytes([obj[52], obj[53]]) as usize;
        // 5 RT_ICON + 1 RT_GROUP_ICON + 1 RT_VERSION = 7 resources -> 7 ADDR32NB relocations
        assert_eq!(num_relocs, 7);
        for i in 0..num_relocs {
            let rbase = reloc_ptr + i * 10;
            let sym_idx = u32::from_le_bytes(obj[rbase + 4..rbase + 8].try_into().unwrap());
            let rel_type = u16::from_le_bytes([obj[rbase + 8], obj[rbase + 9]]);
            assert_eq!(sym_idx, 0);
            assert_eq!(rel_type, 3); // IMAGE_REL_AMD64_ADDR32NB
        }

        // Verify root resource directory lists RT_ICON (3), RT_GROUP_ICON (14), RT_VERSION (16).
        let rsrc = &obj[raw_ptr..raw_ptr + raw_size];
        let id_count = u16::from_le_bytes([rsrc[14], rsrc[15]]);
        assert_eq!(id_count, 3);
        let t0 = u32::from_le_bytes(rsrc[16..20].try_into().unwrap());
        let t1 = u32::from_le_bytes(rsrc[24..28].try_into().unwrap());
        let t2 = u32::from_le_bytes(rsrc[32..36].try_into().unwrap());
        assert_eq!([t0, t1, t2], [3, 14, 16]);

        // Verify VS_FIXEDFILEINFO signature 0xFEEF04BD and ProductName "HG Prism" in `.rsrc`.
        let magic = 0xFEEF_04BDu32.to_le_bytes();
        assert!(
            rsrc.windows(4).any(|w| w == magic),
            "VS_FIXEDFILEINFO signature not found in .rsrc"
        );
        let product_utf16: Vec<u8> = "HG Prism"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(
            rsrc.windows(product_utf16.len()).any(|w| w == product_utf16),
            "ProductName 'HG Prism' not found in .rsrc"
        );
        let ver_utf16: Vec<u8> = concat!(env!("CARGO_PKG_VERSION"), ".0")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(
            rsrc.windows(ver_utf16.len()).any(|w| w == ver_utf16),
            "Package version not found in .rsrc"
        );
    }

    #[test]
    fn check_update_menu_label_reflects_package_version() {
        assert_eq!(IDM_CHECK_UPDATE, 1010);
        assert_eq!(
            check_update_menu_label(),
            format!("检查更新 (v{})", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn default_filename_format_matches_pattern() {
        let stem = default_save_stem();
        assert!(stem.starts_with("HGPrism_"));
        assert!(Path::new(&stem).extension().is_none());
    }

    #[test]
    fn segments_roundtrip_without_overwrite() {
        let dir = std::env::temp_dir().join(format!("prism-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("长图.png");
        let img = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 2,
            height: 8195,
            bgra: (0..8195 * 8).map(|n| (n % 251) as u8).collect(),
        };
        assert_eq!(save_parts(&img, &path, 95).unwrap(), 2);
        assert!(save_parts(&img, &path, 95).is_err());
        let mut pixels = Vec::new();
        for i in 1..=2 {
            let p = dir.join(format!("长图_{i:03}.png"));
            pixels.extend(
                CapturedImage::decode_png(&std::fs::read(&p).unwrap())
                    .unwrap()
                    .bgra,
            );
            std::fs::remove_file(p).unwrap();
        }
        assert_eq!(pixels, img.bgra);
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn save_image_to_file_writes_png_and_jpeg() {
        let c = ColorRgba::BLUE;
        let img = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 2,
            height: 2,
            bgra: [c.b, c.g, c.r, c.a].repeat(4),
        };

        let dir = std::env::temp_dir().join("jietu_tray_save_test");
        let _ = fs::create_dir_all(&dir);

        let unsupported = dir.join("out.bmp");
        fs::write(&unsupported, b"original").unwrap();
        assert!(save_image_to_file(&img, &unsupported, 90).is_err());
        assert_eq!(fs::read(unsupported).unwrap(), b"original");
        assert!(save_image_to_file(&img, &dir.join("out"), 90).is_err());
        assert!(save_image_to_file(&img, &dir.join("missing/out.png"), 90).is_err());

        let mut cfg = AppConfig::default();
        assert!(save_copy(&img, &cfg).is_err());
        cfg.save_directory = dir.to_string_lossy().into_owned();
        let first = save_copy(&img, &cfg).unwrap();
        let second = save_copy(&img, &cfg).unwrap();
        assert_ne!(first, second);
        assert!(first.is_file() && second.is_file());

        let png_path = dir.join("out.png");
        save_image_to_file(&img, &png_path, 90).expect("save png");
        let png_bytes = fs::read(&png_path).expect("read png");
        assert_eq!(&png_bytes[0..8], b"\x89PNG\r\n\x1a\n");

        let jpg_path = dir.join("out.JPEG");
        save_image_to_file(&img, &jpg_path, 85).expect("save jpeg");
        let jpg_bytes = fs::read(&jpg_path).expect("read jpeg");
        assert_eq!(&jpg_bytes[0..2], &[0xFF, 0xD8]);

        let _ = fs::remove_dir_all(&dir);
    }
}
