//! Interactive scrolling long screenshot controller and fast GDI region capture.

pub mod stitch;

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
    RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWCP_ROUNDSMALL, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GdiFlush,
    GetDC, InvalidateRect, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor,
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HBRUSH,
    HDC, HFONT, HGDIOBJ, HPEN, OUT_TT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, IsChild,
    KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SetCursorPos,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, BS_OWNERDRAW, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HMENU,
    IDC_ARROW, LWA_COLORKEY, MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_SHOWNOACTIVATE, WHEEL_DELTA, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_DRAWITEM, WM_ERASEBKGND, WM_KEYDOWN, WM_NCCREATE, WM_PAINT, WM_TIMER, WNDCLASSEXW,
    WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP, WS_VISIBLE,
};

use crate::config::AppConfig;
use crate::scroll::stitch::{ScrollStitcher, StitchOutcome};
use crate::types::{CapturedImage, RectI};

const BORDER_WINDOW_CLASS: PCWSTR = w!("JietuScrollBorderClass");
const BAR_WINDOW_CLASS: PCWSTR = w!("JietuScrollBarClass");

/// Border thickness rendered strictly OUTSIDE `region_screen` so `BitBlt(region_screen)`
/// never captures the indicator border.
pub(crate) const BORDER_THICKNESS: i32 = 3;

const BAR_WIDTH: i32 = 576;
const BAR_HEIGHT: i32 = 76;
const BAR_GAP: i32 = 10;

const SCROLL_TIMER_ID: usize = 1;
const KEY_POLL_TIMER_ID: usize = 2;
const INITIAL_CAPTURE_DELAY_MS: u32 = 100;
const KEY_POLL_INTERVAL_MS: u32 = 60;
const UNCHANGED_STOP_THRESHOLD: u32 = 3;
const SCROLL_WHEEL_NOTCHES: i32 = 3;

const IDC_BTN_PAUSE_RESUME: u16 = 3001;
const IDC_BTN_COPY: u16 = 3002;
const IDC_BTN_SAVE: u16 = 3003;
const IDC_BTN_PIN: u16 = 3004;
const IDC_BTN_CANCEL: u16 = 3005;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const COLOR_KEY_MAGENTA: COLORREF = rgb(255, 0, 255);
const COLOR_BORDER_ACTIVE: COLORREF = rgb(34, 211, 238); // #22D3EE cyan
const COLOR_BORDER_PAUSED: COLORREF = rgb(245, 158, 11); // #F59E0B amber
const COLOR_BORDER_DONE: COLORREF = rgb(16, 185, 129); // #10B981 emerald

const COLOR_BAR_BG: COLORREF = rgb(15, 23, 42); // #0F172A
const COLOR_BAR_BORDER: COLORREF = rgb(51, 65, 85); // #334155
const COLOR_TEXT_MAIN: COLORREF = rgb(248, 250, 252); // #F8FAFC
const COLOR_BTN_BG: COLORREF = rgb(30, 41, 59); // #1E293B
const COLOR_BTN_BG_PRESSED: COLORREF = rgb(51, 65, 85); // #334155
const COLOR_BTN_BORDER: COLORREF = rgb(71, 85, 105); // #475569
const COLOR_BTN_PRIMARY_BG: COLORREF = rgb(14, 165, 233); // #0EA5E9
const COLOR_BTN_PRIMARY_PRESSED: COLORREF = rgb(2, 132, 199); // #0284C7
const COLOR_BTN_PRIMARY_BORDER: COLORREF = rgb(56, 189, 248); // #38BDF8
const COLOR_BTN_CANCEL_BG: COLORREF = rgb(127, 29, 29); // #7F1D1D
const COLOR_BTN_CANCEL_PRESSED: COLORREF = rgb(153, 27, 27); // #991B1B
const COLOR_BTN_CANCEL_BORDER: COLORREF = rgb(185, 28, 28); // #B91C1C

/// Final action chosen by the user when finishing a scrolling long screenshot session.
pub enum ScrollCaptureAction {
    Cancelled,
    CopyToClipboard(CapturedImage),
    SaveToFile(CapturedImage),
    PinToScreen {
        image: CapturedImage,
        screen_x: i32,
        screen_y: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollMode {
    Running,
    Paused,
    ReachedBottom,
    HeightLimit,
    CaptureFailed,
    NoOverlap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishKind {
    Copy,
    Save,
    Pin,
}

// ---------------------------------------------------------------------------
// RAII GDI guards
// ---------------------------------------------------------------------------

struct ScreenDcGuard(HDC);
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDcGuard(HDC);
impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

struct BrushGuard(HBRUSH);
impl Drop for BrushGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

struct PenGuard(HPEN);
impl Drop for PenGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

struct FontGuard(HFONT);
impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

struct SelectObjectGuard {
    dc: HDC,
    prev: HGDIOBJ,
}
impl Drop for SelectObjectGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                let _ = SelectObject(self.dc, self.prev);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fast sub-millisecond GDI region capture
// ---------------------------------------------------------------------------

/// Captures only `region` (in virtual desktop screen coordinates) via GDI `BitBlt`
/// into an opaque top-down 32bpp BGRA [`CapturedImage`].
pub fn capture_region_gdi(region: RectI) -> Result<CapturedImage, String> {
    let r = region.normalized();
    let width = r.width();
    let height = r.height();
    if width <= 0 || height <= 0 {
        return Err(format!(
            "cannot capture empty region: {}x{}",
            width, height
        ));
    }

    let width_u32 = width as u32;
    let height_u32 = height as u32;
    let byte_len = (width_u32 as usize)
        .checked_mul(height_u32 as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "region capture dimensions overflow buffer size".to_string())?;

    let screen_dc_raw = unsafe { GetDC(None) };
    if screen_dc_raw.is_invalid() {
        return Err("GetDC(None) failed".to_string());
    }
    let screen_dc = ScreenDcGuard(screen_dc_raw);

    let mem_dc_raw = unsafe { CreateCompatibleDC(screen_dc.0) };
    if mem_dc_raw.is_invalid() {
        return Err("CreateCompatibleDC failed".to_string());
    }
    let mem_dc = MemDcGuard(mem_dc_raw);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // Top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: Default::default(),
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let hbitmap_raw = unsafe {
        CreateDIBSection(
            mem_dc.0,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
    }
    .map_err(|e| format!("CreateDIBSection failed: {e}"))?;

    if hbitmap_raw.is_invalid() || bits_ptr.is_null() {
        return Err("CreateDIBSection returned invalid handle or null pixel buffer".to_string());
    }
    let bitmap = BitmapGuard(hbitmap_raw);

    let prev_obj = unsafe { SelectObject(mem_dc.0, HGDIOBJ(bitmap.0 .0)) };
    if prev_obj.is_invalid() {
        return Err("SelectObject failed for region DIB section".to_string());
    }
    let _select_guard = SelectObjectGuard {
        dc: mem_dc.0,
        prev: prev_obj,
    };

    unsafe {
        BitBlt(
            mem_dc.0,
            0,
            0,
            width,
            height,
            screen_dc.0,
            r.left,
            r.top,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .map_err(|e| format!("BitBlt failed: {e}"))?;

    unsafe {
        let _ = GdiFlush();
    }

    let mut bgra = vec![0u8; byte_len];
    unsafe {
        ptr::copy_nonoverlapping(bits_ptr as *const u8, bgra.as_mut_ptr(), byte_len);
    }

    for px in bgra.as_chunks_mut::<4>().0 {
        px[3] = 0xFF;
    }

    Ok(CapturedImage {
        origin_x: r.left,
        origin_y: r.top,
        width: width_u32,
        height: height_u32,
        bgra,
    })
}

// ---------------------------------------------------------------------------
// Pure layout & status helpers
// ---------------------------------------------------------------------------

/// Computes the outer border window rectangle so the `BORDER_THICKNESS`-pixel drawn ring
/// lies strictly outside `region` and never intersects captured pixels.
pub(crate) fn compute_border_window_rect(region: RectI) -> RectI {
    let r = region.normalized();
    RectI::new(
        r.left.saturating_sub(BORDER_THICKNESS),
        r.top.saturating_sub(BORDER_THICKNESS),
        r.right.saturating_add(BORDER_THICKNESS),
        r.bottom.saturating_add(BORDER_THICKNESS),
    )
}

/// Computes the floating control bar position inside `virtual_screen`, preferring placement
/// strictly below or above `region` so the bar never overlaps the captured area.
pub(crate) fn compute_control_bar_rect(
    region: RectI,
    virtual_screen: RectI,
    bar_w: i32,
    bar_h: i32,
) -> RectI {
    let r = region.normalized();
    let vs = virtual_screen.normalized();
    let margin = 8;

    let min_x = vs.left + margin;
    let max_x = (vs.right - bar_w - margin).max(min_x);
    let centered_x = (r.left + (r.width() - bar_w) / 2).clamp(min_x, max_x);

    // 1. Prefer neatly below the capture region.
    let below_y = r.bottom + BORDER_THICKNESS + BAR_GAP;
    if below_y + bar_h <= vs.bottom - margin {
        return RectI::from_xywh(centered_x, below_y, bar_w, bar_h);
    }

    // 2. Otherwise neatly above the capture region.
    let above_y = r.top - BORDER_THICKNESS - BAR_GAP - bar_h;
    if above_y >= vs.top + margin {
        return RectI::from_xywh(centered_x, above_y, bar_w, bar_h);
    }

    // 3. Try right or left side if vertical space is exhausted (e.g. full-height selection).
    let min_y = vs.top + margin;
    let max_y = (vs.bottom - bar_h - margin).max(min_y);
    let centered_y = (r.top + (r.height() - bar_h) / 2).clamp(min_y, max_y);

    let right_x = r.right + BORDER_THICKNESS + BAR_GAP;
    if right_x + bar_w <= vs.right - margin {
        return RectI::from_xywh(right_x, centered_y, bar_w, bar_h);
    }

    let left_x = r.left - BORDER_THICKNESS - BAR_GAP - bar_w;
    if left_x >= vs.left + margin {
        return RectI::from_xywh(left_x, centered_y, bar_w, bar_h);
    }

    // 4. Fallback: top-center of virtual screen.
    RectI::from_xywh(centered_x, vs.top + 12, bar_w, bar_h)
}

fn format_status_text(
    mode: ScrollMode,
    frame_count: usize,
    dims: (u32, u32),
    reached_max_frames: bool,
) -> String {
    match mode {
        ScrollMode::Running => {
            if frame_count == 0 {
                "滚动长截图中 · 准备捕获...".to_string()
            } else {
                format!("滚动长截图中 · {} 帧 · {}×{}", frame_count, dims.0, dims.1)
            }
        }
        ScrollMode::Paused => {
            format!("已暂停（可手动滚动） · {} 帧 · {}×{}", frame_count, dims.0, dims.1)
        }
        ScrollMode::CaptureFailed => "截图失败，已暂停 · 按空格重试".into(),
        ScrollMode::NoOverlap => "无法拼接，已暂停 · 请向上滚动至画面重叠后按空格继续".into(),
        ScrollMode::HeightLimit => format!(
            "已达高度上限（{} 像素），请保存后分段截图",
            dims.1
        ),
        ScrollMode::ReachedBottom => {
            if reached_max_frames {
                format!(
                    "已达最大帧数 · {} 帧 · {}×{} · 请选择复制/保存/贴图",
                    frame_count, dims.0, dims.1
                )
            } else {
                format!(
                    "已到达底部 · {} 帧 · {}×{} · 请选择复制/保存/贴图",
                    frame_count, dims.0, dims.1
                )
            }
        }
    }
}

fn border_color_for_mode(mode: ScrollMode) -> COLORREF {
    match mode {
        ScrollMode::Running => COLOR_BORDER_ACTIVE,
        ScrollMode::Paused | ScrollMode::CaptureFailed | ScrollMode::NoOverlap => COLOR_BORDER_PAUSED,
        ScrollMode::ReachedBottom | ScrollMode::HeightLimit => COLOR_BORDER_DONE,
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// Global unfocused hotkey edge-detection
// ---------------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
struct KeyPollState {
    esc: bool,
    space: bool,
    enter: bool,
    ctrl_s: bool,
    ctrl_t: bool,
}

impl KeyPollState {
    fn sample() -> Self {
        unsafe {
            let down = |vk: i32| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0;
            let ctrl = down(VK_CONTROL.0 as i32);
            Self {
                esc: down(VK_ESCAPE.0 as i32),
                space: down(VK_SPACE.0 as i32),
                enter: down(VK_RETURN.0 as i32),
                ctrl_s: ctrl && down(b'S' as i32),
                ctrl_t: ctrl && down(b'T' as i32),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Controller state
// ---------------------------------------------------------------------------

struct ScrollController {
    region: RectI,
    bar_hwnd: HWND,
    border_hwnd: HWND,
    btn_pause_hwnd: HWND,
    font_status: FontGuard,
    font_btn: FontGuard,
    stitcher: Option<ScrollStitcher>,
    mode: ScrollMode,
    delay_ms: u32,
    max_frames: usize,
    first_tick_done: bool,
    capture_failures: u8,
    unchanged_streak: u32,
    reached_max_frames: bool,
    prev_keys: KeyPollState,
    done: bool,
    result: Option<ScrollCaptureAction>,
}

impl ScrollController {
    fn status_text(&self) -> String {
        let (frames, dims) = self
            .stitcher
            .as_ref()
            .map(|s| (s.frame_count(), s.dimensions()))
            .unwrap_or((0, (self.region.width() as u32, self.region.height() as u32)));
        format_status_text(self.mode, frames, dims, self.reached_max_frames)
    }

    fn pause_button_label(&self) -> &'static str {
        match self.mode {
            ScrollMode::HeightLimit => "已达上限",
            ScrollMode::Running => "暂停 (Space)",
            ScrollMode::Paused | ScrollMode::CaptureFailed | ScrollMode::NoOverlap | ScrollMode::ReachedBottom => "继续 (Space)",
        }
    }

    fn finish(&mut self, action: ScrollCaptureAction) {
        self.result = Some(action);
        self.done = true;
    }

    fn finish_with_image(&mut self, kind: FinishKind) {
        let img = self
            .stitcher
            .take()
            .and_then(|s| s.into_image())
            .or_else(|| crate::capture::capture_region(self.region).ok());

        let action = match img {
            Some(image) => match kind {
                FinishKind::Copy => ScrollCaptureAction::CopyToClipboard(image),
                FinishKind::Save => ScrollCaptureAction::SaveToFile(image),
                FinishKind::Pin => ScrollCaptureAction::PinToScreen {
                    image,
                    screen_x: self.region.left,
                    screen_y: self.region.top,
                },
            },
            None => ScrollCaptureAction::Cancelled,
        };
        self.finish(action);
    }

    fn toggle_pause_resume(&mut self) -> (HWND, HWND, COLORREF, &'static str) {
        match self.mode {
            ScrollMode::HeightLimit => {}
            ScrollMode::Running => {
                self.mode = ScrollMode::Paused;
            }
            ScrollMode::Paused | ScrollMode::CaptureFailed | ScrollMode::NoOverlap | ScrollMode::ReachedBottom => {
                if let Some(st) = self.stitcher.as_ref() {
                    if st.frame_count() >= self.max_frames {
                        self.max_frames = self.max_frames.saturating_add(10).min(200);
                    }
                }
                self.capture_failures = 0;
                self.unchanged_streak = 0;
                self.reached_max_frames = false;
                self.mode = ScrollMode::Running;
            }
        }
        (
            self.border_hwnd,
            self.btn_pause_hwnd,
            border_color_for_mode(self.mode),
            self.pause_button_label(),
        )
    }
}

// ---------------------------------------------------------------------------
// Interactive session entry point
// ---------------------------------------------------------------------------

/// Runs an interactive scrolling long screenshot session over `region_screen`.
///
/// Displays a click-through border strictly outside `region_screen` and a floating dark
/// control bar outside the capture area, automatically scrolling and stitching until the
/// bottom or frame cap is reached (or until the user pauses / confirms / cancels).
pub fn run_scroll_capture(
    region_screen: RectI,
    config: &AppConfig,
) -> Result<ScrollCaptureAction, String> {
    let region = region_screen.normalized();
    if region.width() < 16 || region.height() < 16 {
        return Err(format!(
            "scroll capture region too small: {}x{}",
            region.width(),
            region.height()
        ));
    }

    let hmodule = unsafe {
        GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?
    };
    let hinstance = HINSTANCE::from(hmodule);

    register_scroll_window_classes(hinstance)?;

    let virtual_screen = unsafe {
        RectI::from_xywh(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };

    let border_rect = compute_border_window_rect(region);
    let bar_rect = compute_control_bar_rect(region, virtual_screen, BAR_WIDTH, BAR_HEIGHT);

    // 1. Create the click-through outer border frame window.
    let border_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE,
            BORDER_WINDOW_CLASS,
            w!("Jietu Scroll Border"),
            WS_POPUP,
            border_rect.left,
            border_rect.top,
            border_rect.width(),
            border_rect.height(),
            None,
            None,
            hinstance,
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW (scroll border) failed: {e}"))?;

    unsafe {
        SetWindowLongPtrW(border_hwnd, GWLP_USERDATA, COLOR_BORDER_ACTIVE.0 as isize);
        let _ = SetLayeredWindowAttributes(border_hwnd, COLOR_KEY_MAGENTA, 255, LWA_COLORKEY);
        let _ = ShowWindow(border_hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(border_hwnd, None, false);
    }

    // 2. Create controller state and floating control bar window.
    let font_status = create_ui_font(15, FW_SEMIBOLD.0 as i32);
    let font_btn = create_ui_font(13, FW_NORMAL.0 as i32);

    let delay_ms = config.scroll_delay_ms.clamp(120, 1000);
    let max_frames = config.scroll_max_frames.clamp(2, 200);

    let state_ptr = Box::into_raw(Box::new(RefCell::new(ScrollController {
        region,
        bar_hwnd: HWND::default(),
        border_hwnd,
        btn_pause_hwnd: HWND::default(),
        font_status,
        font_btn,
        stitcher: Some(ScrollStitcher::new(ScrollStitcher::DEFAULT_MAX_HEIGHT)),
        mode: ScrollMode::Running,
        delay_ms,
        max_frames,
        first_tick_done: false,
        capture_failures: 0,
        unchanged_streak: 0,
        reached_max_frames: false,
        prev_keys: KeyPollState::sample(),
        done: false,
        result: None,
    })));

    let bar_hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            BAR_WINDOW_CLASS,
            w!("Jietu 滚动长截图"),
            WS_POPUP,
            bar_rect.left,
            bar_rect.top,
            bar_rect.width(),
            bar_rect.height(),
            None,
            None,
            hinstance,
            Some(state_ptr as *const c_void),
        )
    } {
        Ok(h) if !h.is_invalid() => h,
        Ok(_) => {
            unsafe {
                let _ = DestroyWindow(border_hwnd);
                drop(Box::from_raw(state_ptr));
            }
            return Err("CreateWindowExW returned invalid HWND for scroll bar".to_string());
        }
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(border_hwnd);
                drop(Box::from_raw(state_ptr));
            }
            return Err(format!("CreateWindowExW (scroll bar) failed: {e}"));
        }
    };

    // Apply Windows 11 rounded corners and create the 5 crisp native owner-drawn buttons.
    let btn_pause_hwnd = create_bar_buttons(bar_hwnd, hinstance);
    unsafe {
        let pref = DWMWCP_ROUNDSMALL;
        let _ = DwmSetWindowAttribute(
            bar_hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const _) as *const c_void,
            size_of::<u32>() as u32,
        );
        if let Ok(mut st) = (*state_ptr).try_borrow_mut() {
            st.bar_hwnd = bar_hwnd;
            st.btn_pause_hwnd = btn_pause_hwnd;
        }
        let _ = ShowWindow(bar_hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(bar_hwnd, None, false);
        let _ = SetTimer(bar_hwnd, SCROLL_TIMER_ID, INITIAL_CAPTURE_DELAY_MS, None);
        let _ = SetTimer(bar_hwnd, KEY_POLL_TIMER_ID, KEY_POLL_INTERVAL_MS, None);
    }

    // 3. Run the modal message loop until finished or quit.
    let mut msg = MSG::default();
    loop {
        if unsafe { (*state_ptr).borrow().done } {
            break;
        }
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 == 0 {
            unsafe {
                PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }
        if ret.0 < 0 {
            break;
        }

        // Intercept keyboard shortcuts even when a child button inside the control bar has focus.
        if msg.message == WM_KEYDOWN {
            let belongs_to_bar = msg.hwnd == bar_hwnd
                || unsafe { IsChild(bar_hwnd, msg.hwnd).as_bool() };
            if belongs_to_bar
                && handle_scroll_keydown(bar_hwnd, unsafe { &*state_ptr }, VIRTUAL_KEY(msg.wParam.0 as u16))
            {
                continue;
            }
        }

        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // 4. Clean up timers, detach userdata, destroy both windows, and take final action.
    unsafe {
        let _ = KillTimer(bar_hwnd, SCROLL_TIMER_ID);
        let _ = KillTimer(bar_hwnd, KEY_POLL_TIMER_ID);
        SetWindowLongPtrW(bar_hwnd, GWLP_USERDATA, 0);
        SetWindowLongPtrW(border_hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(bar_hwnd);
        let _ = DestroyWindow(border_hwnd);
    }

    let boxed = unsafe { Box::from_raw(state_ptr) };
    let action = boxed
        .into_inner()
        .result
        .unwrap_or(ScrollCaptureAction::Cancelled);
    Ok(action)
}

fn register_scroll_window_classes(hinstance: HINSTANCE) -> Result<(), String> {
    unsafe {
        let border_wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(border_wnd_proc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: BORDER_WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&border_wc) == 0 {
            let err = GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW (scroll border) failed: {err:?}"));
            }
        }

        let bar_wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(bar_wnd_proc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: BAR_WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&bar_wc) == 0 {
            let err = GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW (scroll bar) failed: {err:?}"));
            }
        }
    }
    Ok(())
}

fn create_ui_font(height_px: i32, weight: i32) -> FontGuard {
    let font = unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    };
    FontGuard(font)
}

fn create_bar_buttons(bar_hwnd: HWND, hinstance: HINSTANCE) -> HWND {
    let specs: [(u16, &str, i32); 5] = [
        (IDC_BTN_PAUSE_RESUME, "暂停 (Space)", 106),
        (IDC_BTN_COPY, "复制 (Enter)", 106),
        (IDC_BTN_SAVE, "保存 (Ctrl+S)", 110),
        (IDC_BTN_PIN, "贴图 (Ctrl+T)", 108),
        (IDC_BTN_CANCEL, "取消 (Esc)", 96),
    ];

    let mut x = 12;
    let y = 38;
    let h = 28;
    let gap = 6;
    let mut pause_hwnd = HWND::default();

    for (id, label, w_px) in specs {
        let wide = to_wide_null(label);
        let btn = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("BUTTON"),
                PCWSTR(wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
                x,
                y,
                w_px,
                h,
                bar_hwnd,
                HMENU(id as usize as *mut c_void),
                hinstance,
                None,
            )
        }
        .unwrap_or_default();

        if id == IDC_BTN_PAUSE_RESUME {
            pause_hwnd = btn;
        }
        x += w_px + gap;
    }

    pause_hwnd
}

// ---------------------------------------------------------------------------
// Input & scroll tick helpers
// ---------------------------------------------------------------------------

fn handle_scroll_keydown(
    bar_hwnd: HWND,
    cell: &RefCell<ScrollController>,
    vk: VIRTUAL_KEY,
) -> bool {
    let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };

    if vk == VK_ESCAPE {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.finish(ScrollCaptureAction::Cancelled);
        }
        return true;
    }
    if vk == VK_SPACE && !ctrl {
        let ui_update = cell.try_borrow_mut().ok().map(|mut st| st.toggle_pause_resume());
        if let Some((border_hwnd, btn_pause, color, label)) = ui_update {
            apply_mode_ui_update(bar_hwnd, border_hwnd, btn_pause, color, label);
        }
        return true;
    }
    if vk == VK_RETURN && !ctrl {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.finish_with_image(FinishKind::Copy);
        }
        return true;
    }
    if ctrl {
        match vk.0 as u8 {
            b'C' => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.finish_with_image(FinishKind::Copy);
                }
                return true;
            }
            b'S' => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.finish_with_image(FinishKind::Save);
                }
                return true;
            }
            b'T' => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.finish_with_image(FinishKind::Pin);
                }
                return true;
            }
            _ => {}
        }
    }
    false
}

fn apply_mode_ui_update(
    bar_hwnd: HWND,
    border_hwnd: HWND,
    btn_pause: HWND,
    border_color: COLORREF,
    pause_label: &str,
) {
    let wide = to_wide_null(pause_label);
    unsafe {
        if !btn_pause.is_invalid() {
            let _ = SetWindowTextW(btn_pause, PCWSTR(wide.as_ptr()));
            let _ = InvalidateRect(btn_pause, None, false);
        }
        if !border_hwnd.is_invalid() {
            SetWindowLongPtrW(border_hwnd, GWLP_USERDATA, border_color.0 as isize);
            let _ = InvalidateRect(border_hwnd, None, false);
        }
        if !bar_hwnd.is_invalid() {
            let _ = InvalidateRect(bar_hwnd, None, false);
        }
    }
}

fn is_cursor_over_window(hwnd: HWND) -> bool {
    let mut pt = POINT::default();
    let mut rc = RECT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || GetWindowRect(hwnd, &mut rc).is_err() {
            return false;
        }
    }
    pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
}

fn synthesize_wheel_down_in_region(region: RectI, bar_hwnd: HWND) {
    // Do not yank the mouse away if the user is hovering over our control bar to click a button.
    if is_cursor_over_window(bar_hwnd) {
        return;
    }

    let mut pt = POINT::default();
    let cursor_inside_region = unsafe { GetCursorPos(&mut pt).is_ok() }
        && region.contains(pt.x, pt.y);

    if !cursor_inside_region {
        let cx = region.left + region.width() / 2;
        let cy = region.top + region.height() / 2;
        unsafe {
            let _ = SetCursorPos(cx, cy);
        }
    }

    let wheel_delta = -(SCROLL_WHEEL_NOTCHES * (WHEEL_DELTA as i32));
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: wheel_delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        let _ = SendInput(&[input], size_of::<INPUT>() as i32);
    }
}

fn on_scroll_timer(bar_hwnd: HWND, cell: &RefCell<ScrollController>) {
    let (region, delay_ms, switch_timer, mode_before) = match cell.try_borrow_mut() {
        Ok(mut st) => {
            if st.done {
                return;
            }
            let switch = if !st.first_tick_done {
                st.first_tick_done = true;
                true
            } else {
                false
            };
            (st.region, st.delay_ms, switch, st.mode)
        }
        Err(_) => return,
    };

    if switch_timer {
        unsafe {
            let _ = SetTimer(bar_hwnd, SCROLL_TIMER_ID, delay_ms, None);
        }
    }

    // Do not capture or scroll when already finished at bottom; wait for user action or resume.
    if !matches!(mode_before, ScrollMode::Running | ScrollMode::Paused) {
        return;
    }

    let captured = crate::capture::capture_region(region);

    let (should_scroll, ui_sync) = match cell.try_borrow_mut() {
        Ok(mut st) => {
            if st.done {
                return;
            }

            if let Ok(frame) = captured {
                st.capture_failures = 0;
                let outcome = st
                    .stitcher
                    .as_mut()
                    .map(|s| s.push_frame(frame))
                    .unwrap_or(StitchOutcome::Unchanged);

                let frames = st.stitcher.as_ref().map(|s| s.frame_count()).unwrap_or(0);

                match st.mode {
                    _ if st.stitcher.as_ref().is_some_and(ScrollStitcher::at_height_limit) => {
                        st.mode = ScrollMode::HeightLimit;
                    }
                    _ if matches!(outcome, StitchOutcome::NoOverlap { .. }) => {
                        st.mode = ScrollMode::NoOverlap;
                    }
                    ScrollMode::Running => match outcome {
                        StitchOutcome::Unchanged => {
                            st.unchanged_streak += 1;
                            if st.unchanged_streak >= UNCHANGED_STOP_THRESHOLD {
                                st.mode = ScrollMode::ReachedBottom;
                            }
                        }
                        StitchOutcome::FirstFrame
                        | StitchOutcome::Appended { .. }
                        | StitchOutcome::NoOverlap { .. } => {
                            st.unchanged_streak = 0;
                            if frames >= st.max_frames {
                                st.reached_max_frames = true;
                                st.mode = ScrollMode::ReachedBottom;
                            }
                        }
                    },
                    ScrollMode::Paused if frames >= st.max_frames => {
                        st.reached_max_frames = true;
                        st.mode = ScrollMode::ReachedBottom;
                    }
                    _ => {}
                }
            } else {
                st.capture_failures += 1;
                if st.capture_failures >= 3 {
                    st.mode = ScrollMode::CaptureFailed;
                }
            }

            let mode_changed = st.mode != mode_before;
            let sync = (
                mode_changed,
                st.border_hwnd,
                st.btn_pause_hwnd,
                border_color_for_mode(st.mode),
                st.pause_button_label(),
            );
            (st.mode == ScrollMode::Running && st.capture_failures == 0, sync)
        }
        Err(_) => return,
    };

    let (mode_changed, border_hwnd, btn_pause, border_color, pause_label) = ui_sync;
    if mode_changed {
        apply_mode_ui_update(bar_hwnd, border_hwnd, btn_pause, border_color, pause_label);
    } else {
        unsafe {
            let _ = InvalidateRect(bar_hwnd, None, false);
        }
    }

    if should_scroll {
        synthesize_wheel_down_in_region(region, bar_hwnd);
    }
}

fn on_key_poll_timer(bar_hwnd: HWND, cell: &RefCell<ScrollController>) {
    let fg = unsafe { GetForegroundWindow() };
    let bar_focused = fg == bar_hwnd || unsafe { IsChild(bar_hwnd, fg).as_bool() };
    let now = KeyPollState::sample();

    let (edge_esc, edge_space, edge_enter, edge_ctrl_s, edge_ctrl_t) = match cell.try_borrow_mut() {
        Ok(mut st) => {
            let prev = st.prev_keys;
            st.prev_keys = now;
            if st.done || bar_focused {
                return;
            }
            (
                now.esc && !prev.esc,
                now.space && !prev.space,
                now.enter && !prev.enter,
                now.ctrl_s && !prev.ctrl_s,
                now.ctrl_t && !prev.ctrl_t,
            )
        }
        Err(_) => return,
    };

    if edge_esc {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.finish(ScrollCaptureAction::Cancelled);
        }
    } else if edge_space {
        let ui_update = cell.try_borrow_mut().ok().map(|mut st| st.toggle_pause_resume());
        if let Some((border_hwnd, btn_pause, color, label)) = ui_update {
            apply_mode_ui_update(bar_hwnd, border_hwnd, btn_pause, color, label);
        }
    } else if edge_enter {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.finish_with_image(FinishKind::Copy);
        }
    } else if edge_ctrl_s {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.finish_with_image(FinishKind::Save);
        }
    } else if edge_ctrl_t {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.finish_with_image(FinishKind::Pin);
        }
    }
}

// ---------------------------------------------------------------------------
// Window procedures
// ---------------------------------------------------------------------------

unsafe extern "system" fn border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);

                // Fill interior with magenta color key (100% transparent via LWA_COLORKEY).
                let key_brush = BrushGuard(CreateSolidBrush(COLOR_KEY_MAGENTA));
                let _ = FillRect(hdc, &rc, key_brush.0);

                // Draw crisp 3px border strictly along the outer BORDER_THICKNESS ring.
                let raw_color = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32;
                let border_color = if raw_color == 0 {
                    COLOR_BORDER_ACTIVE
                } else {
                    COLORREF(raw_color)
                };
                let border_brush = BrushGuard(CreateSolidBrush(border_color));
                let t = BORDER_THICKNESS;

                let top_strip = RECT {
                    left: rc.left,
                    top: rc.top,
                    right: rc.right,
                    bottom: (rc.top + t).min(rc.bottom),
                };
                let bottom_strip = RECT {
                    left: rc.left,
                    top: (rc.bottom - t).max(rc.top),
                    right: rc.right,
                    bottom: rc.bottom,
                };
                let left_strip = RECT {
                    left: rc.left,
                    top: rc.top,
                    right: (rc.left + t).min(rc.right),
                    bottom: rc.bottom,
                };
                let right_strip = RECT {
                    left: (rc.right - t).max(rc.left),
                    top: rc.top,
                    right: rc.right,
                    bottom: rc.bottom,
                };

                let _ = FillRect(hdc, &top_strip, border_brush.0);
                let _ = FillRect(hdc, &bottom_strip, border_brush.0);
                let _ = FillRect(hdc, &left_strip, border_brush.0);
                let _ = FillRect(hdc, &right_strip, border_brush.0);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        if !cs.lpCreateParams.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ScrollController>;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*state_ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            match wparam.0 {
                SCROLL_TIMER_ID => on_scroll_timer(hwnd, cell),
                KEY_POLL_TIMER_ID => on_key_poll_timer(hwnd, cell),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = (wparam.0 & 0xFFFF) as u16;
            match cmd {
                IDC_BTN_PAUSE_RESUME => {
                    let ui_update = cell
                        .try_borrow_mut()
                        .ok()
                        .map(|mut st| st.toggle_pause_resume());
                    if let Some((border_hwnd, btn_pause, color, label)) = ui_update {
                        apply_mode_ui_update(hwnd, border_hwnd, btn_pause, color, label);
                    }
                }
                IDC_BTN_COPY => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        st.finish_with_image(FinishKind::Copy);
                    }
                }
                IDC_BTN_SAVE => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        st.finish_with_image(FinishKind::Save);
                    }
                }
                IDC_BTN_PIN => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        st.finish_with_image(FinishKind::Pin);
                    }
                }
                IDC_BTN_CANCEL => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        st.finish(ScrollCaptureAction::Cancelled);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            handle_scroll_keydown(hwnd, cell, VIRTUAL_KEY(wparam.0 as u16));
            LRESULT(0)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            draw_bar_button(dis, cell);
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                paint_control_bar(hwnd, hdc, cell);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.finish(ScrollCaptureAction::Cancelled);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, SCROLL_TIMER_ID);
            let _ = KillTimer(hwnd, KEY_POLL_TIMER_ID);
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.done = true;
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_control_bar(hwnd: HWND, hdc: HDC, cell: &RefCell<ScrollController>) {
    let (status_text, dot_color, font_handle) = match cell.try_borrow() {
        Ok(st) => (
            st.status_text(),
            border_color_for_mode(st.mode),
            st.font_status.0,
        ),
        Err(_) => return,
    };

    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);

    // Fill dark slate background (#0F172A) with crisp 1px border.
    let bg_brush = BrushGuard(CreateSolidBrush(COLOR_BAR_BG));
    let _ = FillRect(hdc, &rc, bg_brush.0);

    let border_pen = PenGuard(CreatePen(PS_SOLID, 1, COLOR_BAR_BORDER));
    let _pen_guard = SelectObjectGuard {
        dc: hdc,
        prev: SelectObject(hdc, HGDIOBJ(border_pen.0 .0)),
    };
    let _brush_guard = SelectObjectGuard {
        dc: hdc,
        prev: SelectObject(hdc, HGDIOBJ(bg_brush.0 .0)),
    };
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, 8);

    // Draw live status indicator dot at top-left.
    let dot_brush = BrushGuard(CreateSolidBrush(dot_color));
    let dot_pen = PenGuard(CreatePen(PS_SOLID, 1, dot_color));
    {
        let _dp = SelectObjectGuard {
            dc: hdc,
            prev: SelectObject(hdc, HGDIOBJ(dot_pen.0 .0)),
        };
        let _db = SelectObjectGuard {
            dc: hdc,
            prev: SelectObject(hdc, HGDIOBJ(dot_brush.0 .0)),
        };
        let _ = Ellipse(hdc, 14, 14, 24, 24);
    }

    // Draw status text in top row.
    let _font_guard = if !font_handle.is_invalid() {
        Some(SelectObjectGuard {
            dc: hdc,
            prev: SelectObject(hdc, HGDIOBJ(font_handle.0)),
        })
    } else {
        None
    };

    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, COLOR_TEXT_MAIN);

    let mut wide: Vec<u16> = status_text.encode_utf16().collect();
    let mut text_rc = RECT {
        left: 32,
        top: 8,
        right: rc.right - 12,
        bottom: 31,
    };
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut text_rc,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

unsafe fn draw_bar_button(dis: &DRAWITEMSTRUCT, cell: &RefCell<ScrollController>) {
    let hdc = dis.hDC;
    if hdc.is_invalid() {
        return;
    }

    let id = dis.CtlID as u16;
    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;

    let (label, font_handle) = match cell.try_borrow() {
        Ok(st) => {
            let lbl = match id {
                IDC_BTN_PAUSE_RESUME => st.pause_button_label(),
                IDC_BTN_COPY => "复制 (Enter)",
                IDC_BTN_SAVE => "保存 (Ctrl+S)",
                IDC_BTN_PIN => "贴图 (Ctrl+T)",
                IDC_BTN_CANCEL => "取消 (Esc)",
                _ => "",
            };
            (lbl, st.font_btn.0)
        }
        Err(_) => return,
    };

    let (fill_color, border_color) = match id {
        IDC_BTN_COPY => (
            if pressed {
                COLOR_BTN_PRIMARY_PRESSED
            } else {
                COLOR_BTN_PRIMARY_BG
            },
            COLOR_BTN_PRIMARY_BORDER,
        ),
        IDC_BTN_CANCEL => (
            if pressed {
                COLOR_BTN_CANCEL_PRESSED
            } else {
                COLOR_BTN_CANCEL_BG
            },
            COLOR_BTN_CANCEL_BORDER,
        ),
        _ => (
            if pressed {
                COLOR_BTN_BG_PRESSED
            } else {
                COLOR_BTN_BG
            },
            COLOR_BTN_BORDER,
        ),
    };

    // Clear button background with bar background first so rounded corners stay crisp.
    let bar_bg = BrushGuard(CreateSolidBrush(COLOR_BAR_BG));
    let _ = FillRect(hdc, &dis.rcItem, bar_bg.0);

    let fill_brush = BrushGuard(CreateSolidBrush(fill_color));
    let pen = PenGuard(CreatePen(PS_SOLID, 1, border_color));
    {
        let _bg = SelectObjectGuard {
            dc: hdc,
            prev: SelectObject(hdc, HGDIOBJ(fill_brush.0 .0)),
        };
        let _pg = SelectObjectGuard {
            dc: hdc,
            prev: SelectObject(hdc, HGDIOBJ(pen.0 .0)),
        };
        let _ = RoundRect(
            hdc,
            dis.rcItem.left,
            dis.rcItem.top,
            dis.rcItem.right,
            dis.rcItem.bottom,
            6,
            6,
        );
    }

    let _font_guard = if !font_handle.is_invalid() {
        Some(SelectObjectGuard {
            dc: hdc,
            prev: SelectObject(hdc, HGDIOBJ(font_handle.0)),
        })
    } else {
        None
    };

    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, COLOR_TEXT_MAIN);

    let mut wide: Vec<u16> = label.encode_utf16().collect();
    let mut text_rc = dis.rcItem;
    if pressed {
        text_rc.top += 1;
        text_rc.bottom += 1;
    }
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut text_rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_ring_is_strictly_outside_capture_region() {
        let region = RectI::new(100, 150, 900, 750);
        let border = compute_border_window_rect(region);

        // Outer window wraps region by BORDER_THICKNESS on all 4 sides.
        assert_eq!(border.left, region.left - BORDER_THICKNESS);
        assert_eq!(border.top, region.top - BORDER_THICKNESS);
        assert_eq!(border.right, region.right + BORDER_THICKNESS);
        assert_eq!(border.bottom, region.bottom + BORDER_THICKNESS);

        // Verify all 4 drawn border strips in screen coordinates have empty intersection with `region`.
        let top_strip = RectI::new(border.left, border.top, border.right, border.top + BORDER_THICKNESS);
        let bottom_strip = RectI::new(border.left, border.bottom - BORDER_THICKNESS, border.right, border.bottom);
        let left_strip = RectI::new(border.left, border.top, border.left + BORDER_THICKNESS, border.bottom);
        let right_strip = RectI::new(border.right - BORDER_THICKNESS, border.top, border.right, border.bottom);

        assert!(top_strip.intersect(&region).is_empty());
        assert!(bottom_strip.intersect(&region).is_empty());
        assert!(left_strip.intersect(&region).is_empty());
        assert!(right_strip.intersect(&region).is_empty());
    }

    #[test]
    fn control_bar_never_overlaps_capture_region_when_space_exists() {
        let vs = RectI::new(0, 0, 1920, 1080);

        // Standard center selection -> placed below.
        let center_region = RectI::new(400, 200, 1200, 700);
        let bar_below = compute_control_bar_rect(center_region, vs, BAR_WIDTH, BAR_HEIGHT);
        assert!(bar_below.intersect(&center_region).is_empty());
        assert!(bar_below.top >= center_region.bottom + BORDER_THICKNESS);

        // Selection reaching bottom of screen -> placed above.
        let bottom_region = RectI::new(400, 300, 1200, 1060);
        let bar_above = compute_control_bar_rect(bottom_region, vs, BAR_WIDTH, BAR_HEIGHT);
        assert!(bar_above.intersect(&bottom_region).is_empty());
        assert!(bar_above.bottom <= bottom_region.top - BORDER_THICKNESS);

        // Full-height selection on left half -> placed to the right.
        let tall_left = RectI::new(50, 10, 900, 1070);
        let bar_right = compute_control_bar_rect(tall_left, vs, BAR_WIDTH, BAR_HEIGHT);
        assert!(bar_right.intersect(&tall_left).is_empty());
        assert!(bar_right.left >= tall_left.right + BORDER_THICKNESS);
    }

    #[test]
    fn capture_region_gdi_rejects_empty_rect() {
        assert!(capture_region_gdi(RectI::new(10, 10, 10, 50)).is_err());
        assert!(capture_region_gdi(RectI::new(10, 50, 50, 50)).is_err());
    }

    #[test]
    fn status_text_formats_all_modes() {
        for mode in [ScrollMode::NoOverlap, ScrollMode::CaptureFailed] {
            assert!(format_status_text(mode, 2, (800, 600), false).contains("暂停"));
        }
        let running = format_status_text(ScrollMode::Running, 3, (800, 2140), false);
        assert!(running.contains("3 帧") && running.contains("800×2140"));

        let paused = format_status_text(ScrollMode::Paused, 5, (800, 3000), false);
        assert!(paused.contains("已暂停") && paused.contains("5 帧"));

        let bottom = format_status_text(ScrollMode::ReachedBottom, 8, (800, 4200), false);
        assert!(bottom.contains("已到达底部"));

        let capped = format_status_text(ScrollMode::ReachedBottom, 30, (800, 10000), true);
        assert!(capped.contains("已达最大帧数"));
        let limit = format_status_text(ScrollMode::HeightLimit, 10, (800, 16384), false);
        assert!(limit.contains("高度上限") && limit.contains("16384"));
        assert!(!limit.contains("底部"));
    }
}
