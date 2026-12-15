//! Always-on-top floating pinned screenshot windows rendered with Direct2D.

use std::cell::RefCell;
use std::mem::size_of;
use std::ptr;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Once};

use windows::core::{w, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWCP_ROUNDSMALL, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, GdiFlush, InvalidateRect, ScreenToClient, SelectObject, SetBkMode,
    SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_EDITCONTROL, DT_EXPANDTABS,
    DT_LEFT, DT_NOPREFIX, DT_TOP, DT_WORDBREAK, FF_SWISS, FW_NORMAL, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_TT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_NUMPAD0,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TrackPopupMenu, CREATESTRUCTW, CS_DBLCLKS, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, GWL_EXSTYLE, HTCLIENT, HWND_TOPMOST, IDC_IBEAM, IDC_SIZEALL, LWA_ALPHA,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::{self, AppConfig};
use crate::ocr::{self, OcrLineBox};
use crate::platform::{clipboard, tray};
use crate::types::CapturedImage;

mod session;

const PIN_WINDOW_CLASS: PCWSTR = w!("JietuPinWindowClass");

const WM_PIN_SET_CLICKTHROUGH: u32 = WM_APP + 201;
const WM_PIN_OCR_READY: u32 = WM_APP + 202;

const IDM_PIN_COPY: u32 = 2001;
const IDM_PIN_SAVE: u32 = 2002;
const IDM_PIN_RESET: u32 = 2003;
const IDM_PIN_CLICKTHROUGH: u32 = 2004;
const IDM_PIN_CLOSE: u32 = 2005;
const IDM_PIN_CLOSE_ALL: u32 = 2006;
const IDM_PIN_COLLAPSE: u32 = 2007;
const IDM_PIN_OCR: u32 = 2008;
const IDM_PIN_TRANSLATE: u32 = 2009;
const IDM_PIN_COPY_SELECTED_TEXT: u32 = 2010;
const IDM_PIN_TRANSLATE_SELECTED_TEXT: u32 = 2011;

const HUD_TIMER_ID: usize = 1;
const HUD_DURATION_MS: u32 = 900;

const THUMBNAIL_SIZE: i32 = 72;

const MIN_SCALE: f32 = 0.1;
const MAX_SCALE: f32 = 5.0;
const MIN_OPACITY: f32 = 0.2;
const MAX_OPACITY: f32 = 1.0;
const MIN_WINDOW_DIM: i32 = 16;

static REGISTER_CLASS_ONCE: Once = Once::new();

/// Manages all active always-on-top pinned screenshot windows.
pub struct PinManager {
    owner_hwnd: HWND,
    windows: Rc<RefCell<Vec<HWND>>>,
    factory: Option<ID2D1Factory>,
    dwrite_factory: Option<IDWriteFactory>,
}

impl Default for PinManager {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn work_area(x: i32, y: i32) -> RECT {
    use windows::Win32::Graphics::Gdi::{
        MonitorFromPoint, GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(
            MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST),
            &mut info,
        );
    }
    info.rcWork
}

fn fit_pin(x: i32, y: i32, w: u32, h: u32, area: RECT) -> (i32, i32, i32, i32, f32) {
    let aw = (area.right - area.left).max(MIN_WINDOW_DIM);
    let ah = (area.bottom - area.top).max(MIN_WINDOW_DIM);
    let scale = (aw as f32 / w as f32)
        .min(ah as f32 / h as f32)
        .clamp(MIN_SCALE, 1.);
    let width = ((w as f32 * scale).round() as i32).max(MIN_WINDOW_DIM);
    let height = ((h as f32 * scale).round() as i32).max(MIN_WINDOW_DIM);
    (
        x.clamp(area.left, (area.right - width).max(area.left)),
        y.clamp(area.top, (area.bottom - height).max(area.top)),
        width,
        height,
        scale,
    )
}

#[test]
fn long_pin_stays_on_negative_monitor() {
    let work = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1040,
    };
    for height in [8192, 5424, 16384] {
        let (x, y, w, h, scale) = fit_pin(-1080, -14460, 1000, height, work);
        assert!(x >= work.left && x + w <= work.right && y >= 0 && y < work.bottom && scale < 1.);
        if height <= 8192 {
            assert!(y + h <= work.bottom);
        }
    }
}

impl PinManager {
    /// Creates an empty `PinManager`.
    pub fn new() -> Self {
        Self {
            owner_hwnd: HWND::default(),
            windows: Rc::new(RefCell::new(Vec::new())),
            factory: None,
            dwrite_factory: None,
        }
    }

    /// Sets the controller/owner HWND used when pin windows spawn OCR/translation result windows.
    pub fn set_owner(&mut self, owner: HWND) {
        self.owner_hwnd = owner;
    }

    fn ensure_factory(&mut self) -> Result<ID2D1Factory, String> {
        if let Some(ref factory) = self.factory {
            return Ok(factory.clone());
        }
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
        self.factory = Some(factory.clone());
        Ok(factory)
    }

    fn ensure_dwrite_factory(&mut self) -> Result<IDWriteFactory, String> {
        if let Some(ref dwrite) = self.dwrite_factory {
            return Ok(dwrite.clone());
        }
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
        self.dwrite_factory = Some(dwrite.clone());
        Ok(dwrite)
    }

    /// Creates a new borderless, topmost pinned window displaying `img` at `(screen_x, screen_y)`.
    pub fn create_pin(
        &mut self,
        img: impl Into<Arc<CapturedImage>>,
        screen_x: i32,
        screen_y: i32,
        config: &AppConfig,
    ) -> Result<(), String> {
        let img = img.into();
        if img.width == 0 || img.height == 0 {
            return Err("cannot pin an empty image".to_string());
        }
        let expected = img
            .stride()
            .checked_mul(img.height as usize)
            .ok_or_else(|| "pinned image dimensions overflow".to_string())?;
        if img.bgra.len() != expected {
            return Err(format!(
                "invalid BGRA buffer length: expected {expected}, got {}",
                img.bgra.len()
            ));
        }

        ensure_pin_window_class()?;
        let factory = self.ensure_factory()?;
        let dwrite_factory = self.ensure_dwrite_factory()?;

        let (screen_x, screen_y, width, height, scale) = fit_pin(
            screen_x,
            screen_y,
            img.width,
            img.height,
            work_area(screen_x, screen_y),
        );
        let ocr_img = img.clone();
        let ocr_lang = config.ocr_language.clone();

        let (ocr_tx, ocr_rx) = mpsc::channel();
        let state = RefCell::new(PinWindowState {
            hwnd: HWND::default(),
            owner_hwnd: self.owner_hwnd,
            config: config.clone(),
            ocr_rx,
            factory,
            dwrite_factory,
            render_target: None,
            bitmap: None,
            border_brush: None,
            hud_bg_brush: None,
            hud_text_brush: None,
            sel_highlight_brush: None,
            hud_text_format: None,
            hud_text: None,
            image: img,
            ocr_lines: Vec::new(),
            selecting_text: false,
            text_sel_start: None,
            text_sel_end: None,
            selected_text: String::new(),
            scale,
            opacity: 1.0,
            rotation_quarters: 0,
            flip_h: false,
            flip_v: false,
            click_through: false,
            collapsed: false,
            pre_collapse_scale: scale,
            is_focused: false,
            zoom_step: config.pin_zoom_step.clamp(0.02, 0.5),
            opacity_step: config.pin_opacity_step.clamp(0.02, 0.5),
            default_save_format: config.default_save_format.clone(),
            jpeg_quality: config.jpeg_quality,
            dragging: false,
            drag_offset_x: 0,
            drag_offset_y: 0,
        });
        let pin = Rc::new(PinWindow {
            registry: Rc::clone(&self.windows),
            state,
        });
        let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                PIN_WINDOW_CLASS,
                w!("Jietu Pin"),
                WS_POPUP,
                screen_x,
                screen_y,
                width,
                height,
                HWND::default(),
                None,
                hinstance,
                Some(ptr::from_ref(&pin).cast()),
            )
        };

        let hwnd = match hwnd {
            Ok(h) if !h.is_invalid() => h,
            Ok(_) => {
                return Err("CreateWindowExW returned invalid HWND for pin window".to_string());
            }
            Err(e) => {
                return Err(format!("CreateWindowExW failed for pin window: {e}"));
            }
        };

        self.windows.borrow_mut().push(hwnd);

        unsafe {
            let pref = DWMWCP_ROUNDSMALL;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&pref as *const _) as *const core::ffi::c_void,
                size_of::<u32>() as u32,
            );
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(hwnd, None, false);
        }

        // Spawn lightweight background OCR so Live Text selection becomes ready without lag.
        let hwnd_raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            if let Ok(result) = ocr::recognize_image_detailed(&ocr_img, &ocr_lang) {
                // Each window receives only its own result, even when Windows reuses HWNDs.
                if !result.lines.is_empty() && ocr_tx.send(result.lines).is_ok() {
                    let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                    let _ = unsafe { PostMessageW(target, WM_PIN_OCR_READY, WPARAM(0), LPARAM(0)) };
                }
            }
        });

        Ok(())
    }

    /// Disables click-through (`WS_EX_TRANSPARENT`) on all active pin windows.
    pub fn disable_all_click_through(&mut self) {
        let handles: Vec<HWND> = self.windows.borrow().clone();
        for hwnd in handles {
            unsafe {
                let _ = SendMessageW(hwnd, WM_PIN_SET_CLICKTHROUGH, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Closes and destroys all active pin windows.
    pub fn close_all(&mut self) {
        let handles: Vec<HWND> = self.windows.borrow().clone();
        for hwnd in handles {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    /// Returns the number of currently open pin windows.
    pub fn count(&self) -> usize {
        self.windows.borrow().len()
    }
}

impl Drop for PinManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

fn ensure_pin_window_class() -> Result<(), String> {
    let mut reg_err: Option<String> = None;
    REGISTER_CLASS_ONCE.call_once(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS | CS_DROPSHADOW,
            lpfnWndProc: Some(pin_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: PIN_WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            reg_err = Some("RegisterClassExW failed for JietuPinWindowClass".to_string());
        }
    });
    if let Some(err) = reg_err {
        Err(err)
    } else {
        Ok(())
    }
}

struct PinWindow {
    registry: Rc<RefCell<Vec<HWND>>>,
    state: RefCell<PinWindowState>,
}

// Only called for this thread's pin windows. Hold a reference across nested window messages.
unsafe fn pin_for_hwnd(hwnd: HWND) -> Option<Rc<PinWindow>> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PinWindow;
    if ptr.is_null() {
        return None;
    }
    Rc::increment_strong_count(ptr);
    Some(Rc::from_raw(ptr))
}

struct PinWindowState {
    hwnd: HWND,
    owner_hwnd: HWND,
    config: AppConfig,
    ocr_rx: mpsc::Receiver<Vec<OcrLineBox>>,
    factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    render_target: Option<ID2D1HwndRenderTarget>,
    bitmap: Option<ID2D1Bitmap>,
    border_brush: Option<ID2D1SolidColorBrush>,
    hud_bg_brush: Option<ID2D1SolidColorBrush>,
    hud_text_brush: Option<ID2D1SolidColorBrush>,
    sel_highlight_brush: Option<ID2D1SolidColorBrush>,
    hud_text_format: Option<IDWriteTextFormat>,
    hud_text: Option<String>,
    image: Arc<CapturedImage>,
    ocr_lines: Vec<OcrLineBox>,
    selecting_text: bool,
    text_sel_start: Option<(f32, f32)>,
    text_sel_end: Option<(f32, f32)>,
    selected_text: String,
    scale: f32,
    opacity: f32,
    rotation_quarters: u8,
    flip_h: bool,
    flip_v: bool,
    click_through: bool,
    collapsed: bool,
    pre_collapse_scale: f32,
    is_focused: bool,
    zoom_step: f32,
    opacity_step: f32,
    default_save_format: String,
    jpeg_quality: u8,
    dragging: bool,
    drag_offset_x: i32,
    drag_offset_y: i32,
}

impl PinWindowState {
    fn effective_base_size(&self) -> (u32, u32) {
        if self.rotation_quarters % 2 == 1 {
            (self.image.height, self.image.width)
        } else {
            (self.image.width, self.image.height)
        }
    }

    fn desired_window_size(&self) -> (i32, i32) {
        if self.collapsed {
            return (THUMBNAIL_SIZE, THUMBNAIL_SIZE);
        }
        let (bw, bh) = self.effective_base_size();
        let w = ((bw as f32) * self.scale).round() as i32;
        let h = ((bh as f32) * self.scale).round() as i32;
        (w.max(MIN_WINDOW_DIM), h.max(MIN_WINDOW_DIM))
    }

    fn show_hud(&mut self, text: impl Into<String>) {
        self.hud_text = Some(text.into());
        unsafe {
            let _ = SetTimer(self.hwnd, HUD_TIMER_ID, HUD_DURATION_MS, None);
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn live_text_active(&self) -> bool {
        self.rotation_quarters == 0
            && !self.flip_h
            && !self.flip_v
            && !self.collapsed
            && !self.ocr_lines.is_empty()
    }

    fn client_to_image(&self, client_x: i32, client_y: i32) -> (f32, f32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let cw = (rc.right - rc.left).max(1) as f32;
        let ch = (rc.bottom - rc.top).max(1) as f32;
        let sx = cw / (self.image.width.max(1) as f32);
        let sy = ch / (self.image.height.max(1) as f32);
        (client_x as f32 / sx, client_y as f32 / sy)
    }

    fn hit_test_ocr_line(&self, img_x: f32, img_y: f32) -> bool {
        if !self.live_text_active() {
            return false;
        }
        const PAD: f32 = 2.0;
        self.ocr_lines.iter().any(|line| {
            img_x >= line.x - PAD
                && img_x <= line.x + line.w + PAD
                && img_y >= line.y - PAD
                && img_y <= line.y + line.h + PAD
        })
    }

    fn clear_text_selection(&mut self) {
        self.selecting_text = false;
        self.text_sel_start = None;
        self.text_sel_end = None;
        self.selected_text.clear();
    }

    fn toggle_collapse_state(&mut self) -> (i32, i32, i32, i32) {
        self.clear_text_selection();
        if self.collapsed {
            self.collapsed = false;
            self.scale = self.pre_collapse_scale.clamp(MIN_SCALE, MAX_SCALE);
            self.show_hud(format!("{}%", (self.scale * 100.0).round() as i32));
        } else {
            self.pre_collapse_scale = self.scale;
            self.collapsed = true;
            self.hud_text = None;
            unsafe {
                let _ = KillTimer(self.hwnd, HUD_TIMER_ID);
            }
        }
        self.compute_resize_around_center()
    }

    fn discard_device_resources(&mut self) {
        self.bitmap = None;
        self.border_brush = None;
        self.hud_bg_brush = None;
        self.hud_text_brush = None;
        self.sel_highlight_brush = None;
        self.render_target = None;
    }

    fn ensure_device_resources(&mut self) -> Result<(), String> {
        if self.hud_text_format.is_none() {
            let fmt = unsafe {
                self.dwrite_factory.CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0,
                    w!("zh-cn"),
                )
            }
            .map_err(|e| format!("CreateTextFormat (pin hud) failed: {e}"))?;
            unsafe {
                let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            }
            self.hud_text_format = Some(fmt);
        }

        if self.render_target.is_some()
            && self.bitmap.is_some()
            && self.border_brush.is_some()
            && self.hud_bg_brush.is_some()
            && self.hud_text_brush.is_some()
            && self.sel_highlight_brush.is_some()
        {
            return Ok(());
        }

        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let width = (rc.right - rc.left).max(1) as u32;
        let height = (rc.bottom - rc.top).max(1) as u32;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };

        let rt = unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) }
            .map_err(|e| format!("CreateHwndRenderTarget failed: {e}"))?;
        unsafe {
            rt.SetDpi(96.0, 96.0);
        }

        // Premultiply straight BGRA into a buffer for D2D1_ALPHA_MODE_PREMULTIPLIED.
        let mut premul = Vec::with_capacity(self.image.bgra.len());
        for px in self.image.bgra.as_chunks::<4>().0 {
            let a = px[3] as u16;
            if a == 255 {
                premul.extend_from_slice(px);
            } else if a == 0 {
                premul.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                premul.push(((px[0] as u16 * a + 127) / 255) as u8);
                premul.push(((px[1] as u16 * a + 127) / 255) as u8);
                premul.push(((px[2] as u16 * a + 127) / 255) as u8);
                premul.push(px[3]);
            }
        }

        let bmp_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };

        let bitmap = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: self.image.width,
                    height: self.image.height,
                },
                Some(premul.as_ptr() as *const core::ffi::c_void),
                self.image.stride() as u32,
                &bmp_props,
            )
        }
        .map_err(|e| format!("CreateBitmap failed: {e}"))?;

        let border_color = D2D1_COLOR_F {
            r: 0.22,
            g: 0.74,
            b: 0.97,
            a: 0.92,
        };
        let border_brush = unsafe { rt.CreateSolidColorBrush(&border_color, None) }
            .map_err(|e| format!("CreateSolidColorBrush (border) failed: {e}"))?;

        let hud_bg_color = D2D1_COLOR_F {
            r: 15.0 / 255.0,
            g: 23.0 / 255.0,
            b: 42.0 / 255.0,
            a: 0.82,
        };
        let hud_bg_brush = unsafe { rt.CreateSolidColorBrush(&hud_bg_color, None) }
            .map_err(|e| format!("CreateSolidColorBrush (hud bg) failed: {e}"))?;

        let hud_text_color = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let hud_text_brush = unsafe { rt.CreateSolidColorBrush(&hud_text_color, None) }
            .map_err(|e| format!("CreateSolidColorBrush (hud text) failed: {e}"))?;

        let sel_highlight_color = D2D1_COLOR_F {
            r: 56.0 / 255.0,
            g: 189.0 / 255.0,
            b: 248.0 / 255.0,
            a: 0.36,
        };
        let sel_highlight_brush = unsafe { rt.CreateSolidColorBrush(&sel_highlight_color, None) }
            .map_err(|e| format!("CreateSolidColorBrush (sel highlight) failed: {e}"))?;

        self.render_target = Some(rt);
        self.bitmap = Some(bitmap);
        self.border_brush = Some(border_brush);
        self.hud_bg_brush = Some(hud_bg_brush);
        self.hud_text_brush = Some(hud_text_brush);
        self.sel_highlight_brush = Some(sel_highlight_brush);
        Ok(())
    }

    fn render(&mut self) {
        if self.ensure_device_resources().is_err() {
            return;
        }
        let (Some(rt), Some(bitmap), Some(border_brush)) = (
            self.render_target.as_ref(),
            self.bitmap.as_ref(),
            self.border_brush.as_ref(),
        ) else {
            return;
        };

        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let cw = (rc.right - rc.left).max(1) as f32;
        let ch = (rc.bottom - rc.top).max(1) as f32;

        let iw = self.image.width as f32;
        let ih = self.image.height as f32;
        let (bw, bh) = self.effective_base_size();
        let (sx, sy) = if self.collapsed {
            // Preserve aspect ratio with centered cover crop inside the 72x72 thumbnail square.
            let cover = (cw / (bw as f32)).max(ch / (bh as f32));
            (cover, cover)
        } else {
            (cw / (bw as f32), ch / (bh as f32))
        };

        let transform = build_d2d_transform(
            iw,
            ih,
            cw,
            ch,
            sx,
            sy,
            self.rotation_quarters,
            self.flip_h,
            self.flip_v,
        );

        let (border_color, border_width) = if self.collapsed {
            (
                D2D1_COLOR_F {
                    r: 56.0 / 255.0,
                    g: 189.0 / 255.0,
                    b: 248.0 / 255.0,
                    a: 0.96,
                },
                2.0f32,
            )
        } else if self.is_focused {
            (
                D2D1_COLOR_F {
                    r: 56.0 / 255.0,
                    g: 189.0 / 255.0,
                    b: 248.0 / 255.0,
                    a: 0.92,
                },
                1.5f32,
            )
        } else {
            (
                D2D1_COLOR_F {
                    r: 100.0 / 255.0,
                    g: 116.0 / 255.0,
                    b: 139.0 / 255.0,
                    a: 0.80,
                },
                1.5f32,
            )
        };

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.118,
                g: 0.141,
                b: 0.188,
                a: 1.0,
            }));

            rt.SetTransform(&transform);
            let dst = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: iw,
                bottom: ih,
            };
            rt.DrawBitmap(
                bitmap,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );

            // Reset transform, draw Live Text selection highlights, and draw accent border.
            let identity = Matrix3x2::identity();
            rt.SetTransform(&identity);

            if self.live_text_active() && !self.selected_text.is_empty() {
                if let (Some(start), Some(end), Some(sel_brush)) = (
                    self.text_sel_start,
                    self.text_sel_end,
                    self.sel_highlight_brush.as_ref(),
                ) {
                    for line in &self.ocr_lines {
                        for word in &line.words {
                            if ocr::word_intersects_selection(word, start, end) {
                                let wrect = D2D_RECT_F {
                                    left: word.x * sx,
                                    top: word.y * sy,
                                    right: (word.x + word.w) * sx,
                                    bottom: (word.y + word.h) * sy,
                                };
                                rt.FillRectangle(&wrect, sel_brush);
                            }
                        }
                    }
                }
            }

            border_brush.SetColor(&border_color);
            let inset = border_width * 0.5;
            let border_rect = D2D_RECT_F {
                left: inset,
                top: inset,
                right: (cw - inset).max(inset),
                bottom: (ch - inset).max(inset),
            };
            rt.DrawRectangle(&border_rect, border_brush, border_width, None);

            // Draw transient translucent HUD badge at top-left if active.
            if let (Some(hud_str), Some(hud_bg), Some(hud_fg), Some(hud_fmt)) = (
                self.hud_text.as_deref(),
                self.hud_bg_brush.as_ref(),
                self.hud_text_brush.as_ref(),
                self.hud_text_format.as_ref(),
            ) {
                if cw >= 40.0 && ch >= 24.0 {
                    let wide: Vec<u16> = hud_str.encode_utf16().collect();
                    let max_text_w = (cw - 24.0).max(20.0);
                    let measured_w = self
                        .dwrite_factory
                        .CreateTextLayout(&wide, hud_fmt, max_text_w, 28.0)
                        .ok()
                        .and_then(|layout| {
                            let mut metrics = DWRITE_TEXT_METRICS::default();
                            layout
                                .GetMetrics(&mut metrics)
                                .ok()
                                .map(|_| metrics.widthIncludingTrailingWhitespace.max(metrics.width))
                        })
                        .unwrap_or_else(|| (hud_str.chars().count() as f32) * 8.0);

                    let pill_w = (measured_w + 18.0).min((cw - 12.0).max(36.0)).max(36.0);
                    let pill_h = 24.0f32.min((ch - 8.0).max(18.0));
                    let x = 8.0f32.min((cw - pill_w) * 0.5).max(4.0);
                    let y = 8.0f32.min((ch - pill_h) * 0.5).max(4.0);
                    let pill_rect = D2D_RECT_F {
                        left: x,
                        top: y,
                        right: x + pill_w,
                        bottom: y + pill_h,
                    };
                    let rounded = D2D1_ROUNDED_RECT {
                        rect: pill_rect,
                        radiusX: 6.0,
                        radiusY: 6.0,
                    };
                    rt.FillRoundedRectangle(&rounded, hud_bg);
                    rt.DrawText(
                        &wide,
                        hud_fmt,
                        &pill_rect,
                        hud_fg,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            if rt.EndDraw(None, None).is_err() {
                self.discard_device_resources();
            }
        }
    }

    fn resize_render_target(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if let Some(ref rt) = self.render_target {
            if unsafe { rt.Resize(&D2D_SIZE_U { width, height }) }.is_err() {
                self.discard_device_resources();
            }
        }
    }

    fn apply_opacity(&self) {
        let alpha = (self.opacity.clamp(MIN_OPACITY, MAX_OPACITY) * 255.0).round() as u8;
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
    }

    fn compute_resize_around_point(&self, anchor_x: i32, anchor_y: i32) -> (i32, i32, i32, i32) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        let old_w = (rect.right - rect.left).max(1);
        let old_h = (rect.bottom - rect.top).max(1);
        let (new_w, new_h) = self.desired_window_size();

        let rel_x = (anchor_x - rect.left) as f32 / old_w as f32;
        let rel_y = (anchor_y - rect.top) as f32 / old_h as f32;
        let new_left = anchor_x - (rel_x * new_w as f32).round() as i32;
        let new_top = anchor_y - (rel_y * new_h as f32).round() as i32;
        (new_left, new_top, new_w, new_h)
    }

    fn compute_resize_around_center(&self) -> (i32, i32, i32, i32) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        self.compute_resize_around_point(cx, cy)
    }

    fn reset_transform_state(&mut self) -> (i32, i32, i32, i32) {
        self.clear_text_selection();
        self.collapsed = false;
        self.scale = 1.0;
        self.pre_collapse_scale = 1.0;
        self.opacity = 1.0;
        self.rotation_quarters = 0;
        self.flip_h = false;
        self.flip_v = false;
        self.apply_opacity();
        self.show_hud("已重置");
        self.compute_resize_around_center()
    }

    fn transformed_image(&self) -> CapturedImage {
        transform_image(
            &self.image,
            self.rotation_quarters,
            self.flip_h,
            self.flip_v,
        )
    }
}

fn apply_window_bounds(hwnd: HWND, left: i32, top: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            left,
            top,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn apply_click_through(hwnd: HWND, cell: &RefCell<PinWindowState>, enabled: bool) {
    if let Ok(mut state) = cell.try_borrow_mut() {
        state.click_through = enabled;
    } else {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex = if enabled {
            ex | (WS_EX_TRANSPARENT.0 as isize)
        } else {
            ex & !(WS_EX_TRANSPARENT.0 as isize)
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn pin_copy_to_clipboard(hwnd: HWND, cell: &RefCell<PinWindowState>, text: Option<&str>) {
    let (result, success) = if let Some(text) = text {
        (clipboard::copy_text_to_clipboard(hwnd, text), "已复制选中文字")
    } else {
        let img = match cell.try_borrow() {
            Ok(state) => state.transformed_image(),
            Err(_) => return,
        };
        (clipboard::copy_image_to_clipboard(&img), "已复制")
    };
    if let Ok(mut state) = cell.try_borrow_mut() {
        state.show_hud(if result.is_ok() { success } else { "复制失败，请重试" });
    }
}

fn pin_save_as(hwnd: HWND, cell: &RefCell<PinWindowState>) {
    let (img, default_format, jpeg_quality) = match cell.try_borrow() {
        Ok(state) => (
            state.transformed_image(),
            state.default_save_format.clone(),
            state.jpeg_quality,
        ),
        Err(_) => return,
    };
    tray::save_with_retry(hwnd, &img, &default_format, jpeg_quality);
}

fn pin_run_ocr(hwnd: HWND, cell: &RefCell<PinWindowState>, auto_translate: bool) {
    // Always extract owned data and drop the RefCell borrow before running OCR or opening UI windows.
    let (img, owner_hwnd) = match cell.try_borrow() {
        Ok(state) => (
            state.transformed_image(),
            if state.owner_hwnd.is_invalid() {
                hwnd
            } else {
                state.owner_hwnd
            },
        ),
        Err(_) => return,
    };
    // A pin can outlive a settings change. Never reuse a disabled AI endpoint.
    let Ok(current) = AppConfig::load() else {
        crate::platform::tray::show_balloon_tip(owner_hwnd, "识别已取消", "无法读取最新服务设置");
        return;
    };
    crate::ui::result_window::recognize_selection(owner_hwnd, img, auto_translate, current);
}

fn pin_close_all(pin: &PinWindow) {
    let handles = pin.registry.borrow().clone();
    for h in handles {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn show_pin_context_menu(hwnd: HWND, pin: &PinWindow) {
    let cell = &pin.state;
    let (click_through, collapsed, copy_hk, save_hk, ocr_hk, translate_hk, selected_text) = cell
        .try_borrow()
        .map(|s| {
            (
                s.click_through,
                s.collapsed,
                s.config.overlay_copy_hotkey.clone(),
                s.config.overlay_save_hotkey.clone(),
                s.config.ocr_hotkey.clone(),
                s.config.translate_hotkey.clone(),
                s.selected_text.clone(),
            )
        })
        .unwrap_or_else(|_| {
            let def = AppConfig::default();
            (
                false,
                false,
                def.overlay_copy_hotkey,
                def.overlay_save_hotkey,
                def.ocr_hotkey,
                def.translate_hotkey,
                String::new(),
            )
        });

    let copy_label = to_wide_null(&format!("复制图片 ({copy_hk})"));
    let save_label = to_wide_null(&format!("另存为... ({save_hk})"));
    let ocr_label = to_wide_null(&format!("OCR 提取文字 ({ocr_hk})"));
    let translate_label = to_wide_null(&format!("OCR 并翻译 ({translate_hk})"));

    let cmd = unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        if !selected_text.is_empty() {
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                IDM_PIN_COPY_SELECTED_TEXT as usize,
                w!("复制选中文字"),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                IDM_PIN_TRANSLATE_SELECTED_TEXT as usize,
                w!("翻译选中文字"),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_COPY as usize,
            PCWSTR(copy_label.as_ptr()),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_SAVE as usize,
            PCWSTR(save_label.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_OCR as usize,
            PCWSTR(ocr_label.as_ptr()),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_TRANSLATE as usize,
            PCWSTR(translate_label.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_RESET as usize,
            w!("重置缩放与角度 (0)"),
        );
        let collapse_flags = MF_STRING
            | if collapsed {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            hmenu,
            collapse_flags,
            IDM_PIN_COLLAPSE as usize,
            w!("折叠为缩略图 (Shift+双击)"),
        );
        let ct_flags = MF_STRING
            | if click_through {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            hmenu,
            ct_flags,
            IDM_PIN_CLICKTHROUGH as usize,
            w!("鼠标穿透"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_CLOSE as usize,
            w!("关闭贴图 (Esc)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_PIN_CLOSE_ALL as usize,
            w!("关闭全部贴图"),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let selected = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        selected.0 as u32
    };

    if unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } != ptr::from_ref(pin) as isize {
        return;
    }
    match cmd {
        IDM_PIN_COPY_SELECTED_TEXT => {
            if !selected_text.is_empty() {
                pin_copy_to_clipboard(hwnd, cell, Some(&selected_text));
            }
        }
        IDM_PIN_TRANSLATE_SELECTED_TEXT => {
            if !selected_text.is_empty() {
                let owner = cell.try_borrow().ok().map(|state| {
                    if state.owner_hwnd.is_invalid() {
                        hwnd
                    } else {
                        state.owner_hwnd
                    }
                });
                if let Some(owner_hwnd) = owner {
                    let Ok(cfg) = AppConfig::load() else {
                        crate::platform::tray::show_balloon_tip(
                            owner_hwnd,
                            "翻译已取消",
                            "无法读取最新服务设置",
                        );
                        return;
                    };
                    crate::ui::result_window::show_ocr_result_window(
                        owner_hwnd,
                        selected_text,
                        true,
                        cfg,
                    );
                }
            }
        }
        IDM_PIN_COPY => {
            pin_copy_to_clipboard(hwnd, cell, None);
        }
        IDM_PIN_SAVE => pin_save_as(hwnd, cell),
        IDM_PIN_OCR => pin_run_ocr(hwnd, cell, false),
        IDM_PIN_TRANSLATE => pin_run_ocr(hwnd, cell, true),
        IDM_PIN_RESET => {
            let bounds = if let Ok(mut state) = cell.try_borrow_mut() {
                Some(state.reset_transform_state())
            } else {
                None
            };
            if let Some((l, t, w, h)) = bounds {
                apply_window_bounds(hwnd, l, t, w, h);
            }
        }
        IDM_PIN_COLLAPSE => {
            let bounds = if let Ok(mut state) = cell.try_borrow_mut() {
                Some(state.toggle_collapse_state())
            } else {
                None
            };
            if let Some((l, t, w, h)) = bounds {
                apply_window_bounds(hwnd, l, t, w, h);
            }
        }
        IDM_PIN_CLICKTHROUGH => apply_click_through(hwnd, cell, !click_through),
        IDM_PIN_CLOSE => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        IDM_PIN_CLOSE_ALL => pin_close_all(pin),
        _ => {}
    }
}

/// Builds the Direct2D 3x2 affine transform matrix mapping image pixels `(0..iw, 0..ih)`
/// to client pixels `(0..cw, 0..ch)` with flip, 90-degree CW rotation, and scaling.
#[allow(clippy::too_many_arguments)]
fn build_d2d_transform(
    iw: f32,
    ih: f32,
    cw: f32,
    ch: f32,
    sx: f32,
    sy: f32,
    rotation_quarters: u8,
    flip_h: bool,
    flip_v: bool,
) -> Matrix3x2 {
    let fx = if flip_h { -1.0f32 } else { 1.0f32 };
    let fy = if flip_v { -1.0f32 } else { 1.0f32 };

    // Rotation by 90° CW increments in screen coordinates (Y down):
    // 0°:   (x, y) -> ( x,  y)
    // 90°:  (x, y) -> (-y,  x)
    // 180°: (x, y) -> (-x, -y)
    // 270°: (x, y) -> ( y, -x)
    let (cos_r, sin_r) = match rotation_quarters % 4 {
        0 => (1.0f32, 0.0f32),
        1 => (0.0f32, 1.0f32),
        2 => (-1.0f32, 0.0f32),
        _ => (0.0f32, -1.0f32),
    };

    // Row-vector composition:
    // v1 = (x - iw/2, y - ih/2)
    // v2 = (v1.x * fx, v1.y * fy)
    // v3 = (v2.x * cos_r - v2.y * sin_r, v2.x * sin_r + v2.y * cos_r)
    // v4 = (v3.x * sx + cw/2, v3.y * sy + ch/2)
    let m11 = fx * cos_r * sx;
    let m12 = fx * sin_r * sy;
    let m21 = -fy * sin_r * sx;
    let m22 = fy * cos_r * sy;
    let hx = iw * 0.5;
    let hy = ih * 0.5;
    let m31 = cw * 0.5 - hx * m11 - hy * m21;
    let m32 = ch * 0.5 - hx * m12 - hy * m22;

    Matrix3x2 {
        M11: m11,
        M12: m12,
        M21: m21,
        M22: m22,
        M31: m31,
        M32: m32,
    }
}

/// Applies flip and 90° CW rotation to a `CapturedImage` in pure Rust (used for copy/save).
fn transform_image(
    img: &CapturedImage,
    rotation_quarters: u8,
    flip_h: bool,
    flip_v: bool,
) -> CapturedImage {
    let rot = rotation_quarters % 4;
    if rot == 0 && !flip_h && !flip_v {
        return img.clone();
    }

    let w = img.width as usize;
    let h = img.height as usize;
    let (out_w, out_h) = if rot % 2 == 1 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; out_w * out_h * 4];

    for sy in 0..h {
        let fy = if flip_v { h - 1 - sy } else { sy };
        for sx in 0..w {
            let fx = if flip_h { w - 1 - sx } else { sx };
            let (dx, dy) = match rot {
                0 => (fx, fy),
                1 => (h - 1 - fy, fx),
                2 => (w - 1 - fx, h - 1 - fy),
                _ => (fy, w - 1 - fx),
            };
            let src_idx = (sy * w + sx) * 4;
            let dst_idx = (dy * out_w + dx) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&img.bgra[src_idx..src_idx + 4]);
        }
    }

    CapturedImage {
        origin_x: img.origin_x,
        origin_y: img.origin_y,
        width: out_w as u32,
        height: out_h as u32,
        bgra: out,
    }
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let Some(pin) = (cs.lpCreateParams as *const Rc<PinWindow>).as_ref() else {
            return LRESULT(0);
        };
        pin.state.borrow_mut().hwnd = hwnd;
        // CreateWindowExW may fail before or after this point. The caller owns a separate Rc.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(pin.clone()) as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_NCDESTROY {
        let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const PinWindow;
        if !ptr.is_null() {
            let pin = Rc::from_raw(ptr);
            pin.registry.borrow_mut().retain(|&h| h != hwnd);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let Some(pin) = pin_for_hwnd(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    let cell = &pin.state;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.render();
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            let width = (lparam.0 & 0xFFFF) as u32;
            let height = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.resize_render_target(width, height);
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if hit_test == HTCLIENT {
                let alt_down = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let mut pt = POINT::default();
                let over_text = if GetCursorPos(&mut pt).is_ok()
                    && ScreenToClient(hwnd, &mut pt).as_bool()
                {
                    cell.try_borrow()
                        .ok()
                        .map(|s| {
                            if s.selecting_text {
                                true
                            } else if !alt_down {
                                let (ix, iy) = s.client_to_image(pt.x, pt.y);
                                s.hit_test_ocr_line(ix, iy)
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false)
                } else {
                    false
                };
                let cursor_id = if over_text { IDC_IBEAM } else { IDC_SIZEALL };
                if let Ok(cursor) = LoadCursorW(None, cursor_id) {
                    SetCursor(cursor);
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(hwnd);
            let client_x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let client_y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let alt_down = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;

            let mut needs_redraw = false;

            if let Ok(mut state) = cell.try_borrow_mut() {
                let (ix, iy) = state.client_to_image(client_x, client_y);
                if !alt_down && state.hit_test_ocr_line(ix, iy) {
                    state.dragging = false;
                    state.selecting_text = true;
                    state.text_sel_start = Some((ix, iy));
                    state.text_sel_end = Some((ix, iy));
                    state.selected_text.clear();
                    needs_redraw = true;
                } else {
                    if !state.selected_text.is_empty() || state.text_sel_start.is_some() {
                        state.clear_text_selection();
                        needs_redraw = true;
                    }
                    let mut pt = POINT::default();
                    let mut rect = RECT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = GetWindowRect(hwnd, &mut rect);
                    state.dragging = true;
                    state.drag_offset_x = pt.x - rect.left;
                    state.drag_offset_y = pt.y - rect.top;
                }
            }

            let _ = SetCapture(hwnd);
            if needs_redraw {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut handled_text_sel = false;
            if let Ok(mut state) = cell.try_borrow_mut() {
                if state.selecting_text {
                    let client_x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let client_y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    let (raw_ix, raw_iy) = state.client_to_image(client_x, client_y);
                    let ix = raw_ix.clamp(0.0, state.image.width as f32);
                    let iy = raw_iy.clamp(0.0, state.image.height as f32);
                    state.text_sel_end = Some((ix, iy));
                    if let Some(start) = state.text_sel_start {
                        state.selected_text =
                            ocr::extract_selected_text(&state.ocr_lines, start, (ix, iy));
                    }
                    handled_text_sel = true;
                }
            }
            if handled_text_sel {
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            let drag_offset = cell
                .try_borrow()
                .ok()
                .filter(|s| s.dragging)
                .map(|s| (s.drag_offset_x, s.drag_offset_y));
            if let Some((ox, oy)) = drag_offset {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        pt.x - ox,
                        pt.y - oy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER,
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED | WM_KILLFOCUS | WM_ACTIVATE => {
            let focused = match msg {
                WM_KILLFOCUS => Some(false),
                WM_ACTIVATE => Some((wparam.0 & 0xFFFF) != 0),
                _ => None,
            };
            let Ok(mut state) = cell.try_borrow_mut() else {
                return LRESULT(0);
            };
            if let Some(active) = focused {
                state.is_focused = active;
            }
            let mut redraw = focused.is_some();
            if focused != Some(true) {
                state.dragging = false;
                if std::mem::take(&mut state.selecting_text) {
                    if state.selected_text.is_empty() {
                        state.clear_text_selection();
                    }
                    redraw = true;
                }
            }
            // ReleaseCapture sends WM_CAPTURECHANGED synchronously.
            drop(state);
            if focused != Some(true) && msg != WM_CAPTURECHANGED
                && windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() == hwnd
            {
                let _ = ReleaseCapture();
            }
            if redraw {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let shift_down = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let is_collapsed = cell.try_borrow().map(|s| s.collapsed).unwrap_or(false);
            if shift_down || is_collapsed {
                let bounds = if let Ok(mut state) = cell.try_borrow_mut() {
                    Some(state.toggle_collapse_state())
                } else {
                    None
                };
                if let Some((l, t, w, h)) = bounds {
                    apply_window_bounds(hwnd, l, t, w, h);
                }
            } else {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_pin_context_menu(hwnd, &pin);
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.is_focused = true;
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == HUD_TIMER_ID {
                let _ = KillTimer(hwnd, HUD_TIMER_ID);
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.hud_text = None;
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            let ctrl_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;

            if ctrl_down {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    if delta > 0 {
                        state.opacity = (state.opacity + state.opacity_step).min(MAX_OPACITY);
                    } else if delta < 0 {
                        state.opacity = (state.opacity - state.opacity_step).max(MIN_OPACITY);
                    }
                    state.apply_opacity();
                    let pct = (state.opacity * 100.0).round() as i32;
                    state.show_hud(format!("透明度 {pct}%"));
                }
            } else if delta != 0 {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let new_bounds = if let Ok(mut state) = cell.try_borrow_mut() {
                    if state.collapsed {
                        None
                    } else {
                        let factor = 1.0 + state.zoom_step;
                        let new_scale = if delta > 0 {
                            (state.scale * factor).min(MAX_SCALE)
                        } else {
                            (state.scale / factor).max(MIN_SCALE)
                        };
                        let changed = (new_scale - state.scale).abs() > 1e-4;
                        state.scale = new_scale;
                        let pct = (state.scale * 100.0).round() as i32;
                        state.show_hud(format!("{pct}%"));
                        if changed {
                            Some(state.compute_resize_around_point(pt.x, pt.y))
                        } else {
                            None
                        }
                    }
                } else {
                    None
                };
                if let Some((l, t, w, h)) = new_bounds {
                    apply_window_bounds(hwnd, l, t, w, h);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let shift_down = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let alt_down = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;

            if vk == VK_ESCAPE.0 as u32 {
                let cleared_selection = if let Ok(mut state) = cell.try_borrow_mut() {
                    if !state.selected_text.is_empty() || state.text_sel_start.is_some() {
                        state.clear_text_selection();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if cleared_selection {
                    let _ = InvalidateRect(hwnd, None, false);
                } else {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }

            let hotkeys = cell.try_borrow().ok().map(|s| {
                (
                    s.config.overlay_copy_hotkey.clone(),
                    s.config.overlay_save_hotkey.clone(),
                    s.config.ocr_hotkey.clone(),
                    s.config.translate_hotkey.clone(),
                    s.selected_text.clone(),
                )
            });

            if let Some((copy_hk, save_hk, ocr_hk, translate_hk, selected_text)) = hotkeys {
                let is_copy = config::matches_hotkey(&copy_hk, vk, ctrl_down, shift_down, alt_down)
                    || (!selected_text.is_empty()
                        && ctrl_down
                        && !shift_down
                        && !alt_down
                        && vk == 0x43);
                if is_copy {
                    if !selected_text.is_empty() {
                        pin_copy_to_clipboard(hwnd, cell, Some(&selected_text));
                    } else {
                        pin_copy_to_clipboard(hwnd, cell, None);
                    }
                    return LRESULT(0);
                }
                if config::matches_hotkey(&save_hk, vk, ctrl_down, shift_down, alt_down) {
                    pin_save_as(hwnd, cell);
                    return LRESULT(0);
                }
                if config::matches_hotkey(&ocr_hk, vk, ctrl_down, shift_down, alt_down) {
                    pin_run_ocr(hwnd, cell, false);
                    return LRESULT(0);
                }
                if config::matches_hotkey(&translate_hk, vk, ctrl_down, shift_down, alt_down) {
                    pin_run_ocr(hwnd, cell, true);
                    return LRESULT(0);
                }
            }

            if !ctrl_down && !alt_down {
                match vk {
                    0x52 => {
                        // 'R' — rotate 90° CW
                        let bounds = if let Ok(mut state) = cell.try_borrow_mut() {
                            state.clear_text_selection();
                            state.rotation_quarters = (state.rotation_quarters + 1) % 4;
                            let deg = (state.rotation_quarters as u32) * 90;
                            state.show_hud(format!("旋转 {deg}°"));
                            if state.collapsed {
                                None
                            } else {
                                Some(state.compute_resize_around_center())
                            }
                        } else {
                            None
                        };
                        if let Some((l, t, w, h)) = bounds {
                            apply_window_bounds(hwnd, l, t, w, h);
                        }
                        return LRESULT(0);
                    }
                    0x48 => {
                        // 'H' — flip horizontal
                        if let Ok(mut state) = cell.try_borrow_mut() {
                            state.clear_text_selection();
                            state.flip_h = !state.flip_h;
                            let label = if state.flip_h {
                                "水平翻转"
                            } else {
                                "取消水平翻转"
                            };
                            state.show_hud(label);
                        }
                        return LRESULT(0);
                    }
                    0x56 => {
                        // 'V' — flip vertical
                        if let Ok(mut state) = cell.try_borrow_mut() {
                            state.clear_text_selection();
                            state.flip_v = !state.flip_v;
                            let label = if state.flip_v {
                                "垂直翻转"
                            } else {
                                "取消垂直翻转"
                            };
                            state.show_hud(label);
                        }
                        return LRESULT(0);
                    }
                    v if v == 0x30 || v == VK_NUMPAD0.0 as u32 => {
                        // '0' — reset transform
                        let bounds = if let Ok(mut state) = cell.try_borrow_mut() {
                            Some(state.reset_transform_state())
                        } else {
                            None
                        };
                        if let Some((l, t, w, h)) = bounds {
                            apply_window_bounds(hwnd, l, t, w, h);
                        }
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PIN_SET_CLICKTHROUGH => {
            apply_click_through(hwnd, cell, wparam.0 != 0);
            LRESULT(0)
        }
        WM_PIN_OCR_READY => {
            if let Ok(mut state) = cell.try_borrow_mut() {
                if let Ok(lines) = state.ocr_rx.try_recv() {
                    state.ocr_lines = lines;
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, HUD_TIMER_ID);
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.discard_device_resources();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// RAII guard that deletes a GDI memory DC on drop.
struct DcGuard(HDC);

impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// RAII guard that restores the previously selected GDI object and deletes the owned object on drop.
struct SelectedObjGuard {
    hdc: HDC,
    prev: HGDIOBJ,
    obj: HGDIOBJ,
}

impl Drop for SelectedObjGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.hdc.is_invalid() && !self.prev.is_invalid() {
                SelectObject(self.hdc, self.prev);
            }
            if !self.obj.is_invalid() {
                let _ = DeleteObject(self.obj);
            }
        }
    }
}

fn measure_gdi_text(hdc: HDC, text: &str, max_width: i32) -> (i32, i32) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return (0, 16);
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: max_width.max(1),
        bottom: 0,
    };
    let flags = DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_EXPANDTABS;
    unsafe {
        DrawTextW(hdc, &mut wide, &mut rc, flags);
    }
    ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(16))
}

fn create_note_font() -> Result<HFONT, String> {
    let create = |face: PCWSTR| unsafe {
        CreateFontW(
            -16,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            face,
        )
    };
    let font = create(w!("Microsoft YaHei UI"));
    if !font.is_invalid() {
        return Ok(font);
    }
    let fallback = create(w!("Segoe UI"));
    if !fallback.is_invalid() {
        return Ok(fallback);
    }
    Err("CreateFontW failed for note card font".to_string())
}

/// Signed distance from point `(px, py)` to a rounded rectangle `[0..w] x [0..h]` with `radius`.
/// Negative values are inside; positive values are outside.
#[inline]
fn rounded_rect_sdf(px: f32, py: f32, w: f32, h: f32, radius: f32) -> f32 {
    let r = radius.min(w * 0.5).min(h * 0.5);
    let qx = (px - w * 0.5).abs() - (w * 0.5 - r);
    let qy = (py - h * 0.5).abs() - (h * 0.5 - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

/// Renders plain multi-line Chinese/English text into a styled dark-slate rounded note card
/// suitable for pinning onto the screen or copying/saving as an image.
pub fn render_text_to_pin_image(text: &str) -> Result<CapturedImage, String> {
    const PADDING_X: i32 = 16;
    const ACCENT_BAR_H: i32 = 3;
    const PADDING_TOP: i32 = ACCENT_BAR_H + 16;
    const PADDING_BOTTOM: i32 = 16;
    const MIN_CARD_WIDTH: i32 = 160;
    const MIN_CARD_HEIGHT: i32 = 56;
    const MAX_CARD_WIDTH: i32 = 640;
    const MAX_CARD_HEIGHT: i32 = 900;
    const MAX_TEXT_WIDTH: i32 = MAX_CARD_WIDTH - PADDING_X * 2;
    const MAX_TEXT_HEIGHT: i32 = MAX_CARD_HEIGHT - PADDING_TOP - PADDING_BOTTOM;
    const MAX_CHARS_PRECAP: usize = 4000;
    const CORNER_RADIUS: f32 = 8.0;

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim_end();
    if trimmed.trim().is_empty() {
        return Err("cannot render empty text to pin card".to_string());
    }

    let (mut working, mut was_truncated) = if trimmed.chars().count() > MAX_CHARS_PRECAP {
        let end_byte = trimmed
            .char_indices()
            .nth(MAX_CHARS_PRECAP)
            .map(|(idx, _)| idx)
            .unwrap_or(trimmed.len());
        (trimmed[..end_byte].to_string(), true)
    } else {
        (trimmed.to_string(), false)
    };

    let mem_dc = unsafe { CreateCompatibleDC(HDC::default()) };
    if mem_dc.is_invalid() {
        return Err("CreateCompatibleDC failed".to_string());
    }
    let _dc_guard = DcGuard(mem_dc);

    let font = create_note_font()?;
    let prev_font = unsafe { SelectObject(mem_dc, HGDIOBJ(font.0)) };
    let _font_guard = SelectedObjGuard {
        hdc: mem_dc,
        prev: prev_font,
        obj: HGDIOBJ(font.0),
    };

    let (mut measured_w, mut measured_h) = measure_gdi_text(mem_dc, &working, MAX_TEXT_WIDTH);
    if was_truncated || measured_h > MAX_TEXT_HEIGHT {
        was_truncated = true;
        let char_offsets: Vec<usize> = working
            .char_indices()
            .map(|(idx, _)| idx)
            .chain(std::iter::once(working.len()))
            .collect();
        let mut lo = 1usize;
        let mut hi = char_offsets.len().saturating_sub(1);
        let mut best_len = 1usize;
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let byte_end = char_offsets[mid];
            let candidate = format!("{}...", working[..byte_end].trim_end());
            let (_, ch) = measure_gdi_text(mem_dc, &candidate, MAX_TEXT_WIDTH);
            if ch <= MAX_TEXT_HEIGHT {
                best_len = mid;
                lo = mid + 1;
            } else {
                if mid == 0 {
                    break;
                }
                hi = mid - 1;
            }
        }
        let byte_end = char_offsets[best_len];
        working = format!("{}...", working[..byte_end].trim_end());
        let (tw, th) = measure_gdi_text(mem_dc, &working, MAX_TEXT_WIDTH);
        measured_w = tw;
        measured_h = th;
    }
    let _ = was_truncated;

    let card_w = (measured_w + PADDING_X * 2).clamp(MIN_CARD_WIDTH, MAX_CARD_WIDTH) as u32;
    let card_h =
        (measured_h + PADDING_TOP + PADDING_BOTTOM).clamp(MIN_CARD_HEIGHT, MAX_CARD_HEIGHT) as u32;

    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: card_w as i32,
        biHeight: -(card_h as i32), // top-down 32bpp DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut bits: *mut core::ffi::c_void = ptr::null_mut();
    let hbm: HBITMAP = unsafe { CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|e| format!("CreateDIBSection for note card failed: {e}"))?;
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbm.0));
        }
        return Err("CreateDIBSection returned null pixel buffer".to_string());
    }

    let prev_bmp = unsafe { SelectObject(mem_dc, HGDIOBJ(hbm.0)) };
    let _bmp_guard = SelectedObjGuard {
        hdc: mem_dc,
        prev: prev_bmp,
        obj: HGDIOBJ(hbm.0),
    };

    let pixel_count = (card_w as usize) * (card_h as usize);
    let byte_len = pixel_count * 4;

    // Pre-fill DIB with #1E2430 (BGRA: 0x30, 0x24, 0x1E, 0xFF) so GDI anti-aliasing
    // blends text cleanly against the dark-slate card background.
    unsafe {
        let dst_slice = std::slice::from_raw_parts_mut(bits as *mut u8, byte_len);
        for px in dst_slice.as_chunks_mut::<4>().0 {
            px[0] = 0x30;
            px[1] = 0x24;
            px[2] = 0x1E;
            px[3] = 0xFF;
        }
    }

    let mut draw_wide: Vec<u16> = working.encode_utf16().collect();
    let mut text_rect = RECT {
        left: PADDING_X,
        top: PADDING_TOP,
        right: (card_w as i32 - PADDING_X).max(PADDING_X + 1),
        bottom: (card_h as i32 - PADDING_BOTTOM).max(PADDING_TOP + 1),
    };

    unsafe {
        let _ = SetBkMode(mem_dc, TRANSPARENT);
        // #F8FAFC in Win32 COLORREF (0x00BBGGRR)
        let _ = SetTextColor(mem_dc, COLORREF(0x00FC_FAF8));
        DrawTextW(
            mem_dc,
            &mut draw_wide,
            &mut text_rect,
            DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_EXPANDTABS,
        );
        let _ = GdiFlush();
    }

    let mut bgra = unsafe { std::slice::from_raw_parts(bits as *const u8, byte_len).to_vec() };

    // GDI text rendering zeros the alpha byte on touched pixels; restore full opacity first,
    // then paint the top #38BDF8 accent bar, #334155 rounded border, and smooth outer corners.
    let w_f = card_w as f32;
    let h_f = card_h as f32;
    for y in 0..card_h as usize {
        for x in 0..card_w as usize {
            let idx = (y * card_w as usize + x) * 4;
            bgra[idx + 3] = 0xFF;

            let d = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, w_f, h_f, CORNER_RADIUS);
            if d > 0.5 {
                bgra[idx] = 0;
                bgra[idx + 1] = 0;
                bgra[idx + 2] = 0;
                bgra[idx + 3] = 0;
                continue;
            }

            let outer_cov = (0.5 - d).clamp(0.0, 1.0);
            if y < ACCENT_BAR_H as usize {
                // Top accent bar (#38BDF8 -> BGRA: 0xF8, 0xBD, 0x38)
                bgra[idx] = 0xF8;
                bgra[idx + 1] = 0xBD;
                bgra[idx + 2] = 0x38;
                bgra[idx + 3] = (outer_cov * 255.0).round() as u8;
            } else if d >= -1.0 {
                // Crisp 1px rounded slate border (#334155 -> BGRA: 0x55, 0x41, 0x33)
                bgra[idx] = 0x55;
                bgra[idx + 1] = 0x41;
                bgra[idx + 2] = 0x33;
                bgra[idx + 3] = (outer_cov * 255.0).round() as u8;
            } else if outer_cov < 1.0 {
                bgra[idx + 3] = (outer_cov * 255.0).round() as u8;
            }
        }
    }

    Ok(CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: card_w,
        height: card_h,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ColorRgba;
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;

    #[test]
    #[ignore = "requires a desktop for the native pin window"]
    fn native_pin_interrupted_drag_and_text_selection() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        let mut manager = PinManager::new();
        let image = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 100,
            height: 80,
            bgra: vec![255; 100 * 80 * 4],
        };
        manager.create_pin(image, 80, 100, &AppConfig::default()).unwrap();
        let hwnd = manager.windows.borrow()[0];
        unsafe {
            let pin = pin_for_hwnd(hwnd).unwrap();
            let cell = &pin.state;
            cell.borrow_mut().ocr_lines.push(ocr::OcrLineBox {
                text: "test".into(),
                x: 0., y: 0., w: 40., h: 20., words: Vec::new(),
            });
            for (x, selecting) in [(70, false), (10, true)] {
                for event in [WM_KILLFOCUS, WM_ACTIVATE, WM_CAPTURECHANGED,
                    windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE] {
                    SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), LPARAM((10 << 16) | x));
                    assert_eq!(GetCapture(), hwnd);
                    assert_eq!(cell.borrow().selecting_text, selecting);
                    assert_eq!(cell.borrow().dragging, !selecting);
                    if event == WM_CAPTURECHANGED {
                        ReleaseCapture().unwrap();
                    } else {
                        SendMessageW(hwnd, event, WPARAM(0), LPARAM(0));
                    }
                    let state = cell.borrow();
                    assert!(!state.dragging && !state.selecting_text, "event={event} selecting={selecting}");
                    assert!(state.text_sel_start.is_none() && state.text_sel_end.is_none());
                    assert_ne!(GetCapture(), hwnd);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires a desktop for nested pin destruction"]
    fn native_pin_nested_close_detaches_registry_and_late_ocr() {
        let mut manager = PinManager::new();
        let image = render_text_to_pin_image("Hello").unwrap();
        manager.create_pin(image, 0, 0, &AppConfig::default()).unwrap();
        let hwnd = manager.windows.borrow()[0];
        let pin = unsafe { pin_for_hwnd(hwnd).unwrap() };
        let weak = Rc::downgrade(&pin);
        let (tx, rx) = mpsc::channel();
        {
            let mut state = pin.state.borrow_mut();
            state.ocr_rx = rx;
            manager.close_all();
            assert_eq!(manager.count(), 0);
            assert!(!unsafe { IsWindow(hwnd) }.as_bool());
            assert_eq!(state.hwnd, hwnd);
        }
        drop(pin);
        assert!(weak.upgrade().is_none());
        assert!(tx.send(Vec::new()).is_err());
    }

    #[test]
    #[ignore = "native pin, live OCR and Direct2D stress"]
    fn stress_pin_lifecycle() {
        let mut manager = PinManager::new();
        let cfg = AppConfig::default();
        let image = Arc::new(CapturedImage {
            origin_x: 0, origin_y: 0, width: 100, height: 80,
            bgra: vec![255; 100 * 80 * 4],
        });
        crate::stress_tests::measure("pin", 500, || unsafe {
            manager.create_pin(image.clone(), 0, 0, &cfg).unwrap();
            let hwnd = manager.windows.borrow()[0];
            SendMessageW(hwnd, WM_PAINT, WPARAM(0), LPARAM(0));
            let pin = pin_for_hwnd(hwnd).unwrap();
            assert!(pin.state.borrow().bitmap.is_some());
            let weak = Rc::downgrade(&pin);
            drop(pin);
            manager.close_all();
            assert_eq!(manager.count(), 0);
            let start = std::time::Instant::now();
            while Arc::strong_count(&image) > 1 {
                assert!(start.elapsed().as_secs() < 10, "OCR image was not released");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(weak.upgrade().is_none());
        });
    }

    #[test]
    #[ignore = "native pin double click behavior"]
    fn native_pin_double_click_expands_thumbnail_then_closes() {
        let mut manager = PinManager::new();
        let image = render_text_to_pin_image("Hello").unwrap();
        manager.create_pin(image, 0, 0, &AppConfig::default()).unwrap();
        let hwnd = manager.windows.borrow()[0];
        unsafe {
            let pin = pin_for_hwnd(hwnd).unwrap();
            pin.state.borrow_mut().toggle_collapse_state();
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, WPARAM(0), LPARAM(0));
            assert_eq!(manager.count(), 1);
            assert!(!pin.state.borrow().collapsed);
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, WPARAM(0), LPARAM(0));
            assert_eq!(manager.count(), 0);
            assert!(!IsWindow(hwnd).as_bool());
        }
    }

    #[test]
    fn transform_image_rotate_and_flip() {
        // 2x1 image: [RED, BLUE]
        let mut bgra = Vec::new();
        for c in [ColorRgba::RED, ColorRgba::BLUE] {
            bgra.extend_from_slice(&[c.b, c.g, c.r, c.a]);
        }
        let img = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 2,
            height: 1,
            bgra,
        };

        // 90° CW -> 1x2: top=RED, bottom=BLUE
        let r90 = transform_image(&img, 1, false, false);
        assert_eq!((r90.width, r90.height), (1, 2));
        assert_eq!(r90.sample_pixel(0, 0), Some(ColorRgba::RED));
        assert_eq!(r90.sample_pixel(0, 1), Some(ColorRgba::BLUE));

        // Flip H -> 2x1: [BLUE, RED]
        let fh = transform_image(&img, 0, true, false);
        assert_eq!((fh.width, fh.height), (2, 1));
        assert_eq!(fh.sample_pixel(0, 0), Some(ColorRgba::BLUE));
        assert_eq!(fh.sample_pixel(1, 0), Some(ColorRgba::RED));

        // 180° -> 2x1: [BLUE, RED]
        let r180 = transform_image(&img, 2, false, false);
        assert_eq!(r180.sample_pixel(0, 0), Some(ColorRgba::BLUE));
        assert_eq!(r180.sample_pixel(1, 0), Some(ColorRgba::RED));
    }

    #[test]
    fn pin_manager_starts_empty() {
        let mut pm = PinManager::new();
        assert_eq!(pm.count(), 0);
        let fake_owner = HWND(0x1234usize as *mut core::ffi::c_void);
        pm.set_owner(fake_owner);
        assert_eq!(pm.owner_hwnd, fake_owner);
    }

    #[test]
    fn render_text_to_pin_image_produces_styled_card_with_rendered_pixels() {
        let img = render_text_to_pin_image("Hello 世界\nLine 2")
            .expect("render Chinese/English note card");
        assert!(img.width >= 160 && img.width <= 640);
        assert!(img.height >= 56 && img.height <= 900);
        assert_eq!(img.bgra.len(), (img.width as usize) * (img.height as usize) * 4);

        // Top accent bar near center should be #38BDF8.
        let accent = img
            .sample_pixel((img.width / 2) as i32, 1)
            .expect("accent pixel");
        assert_eq!(accent, ColorRgba::new(0x38, 0xBD, 0xF8, 0xFF));

        // Text body region must contain bright rendered glyph pixels (#F8FAFC blended over #1E2430)
        // with full opacity (not alpha-zeroed by GDI).
        let mut bright_text_pixels = 0usize;
        for y in 16..(img.height - 12) {
            for x in 12..(img.width - 12) {
                let px = img.sample_pixel(x as i32, y as i32).unwrap();
                assert_eq!(px.a, 255, "interior pixel ({x},{y}) must remain opaque");
                if px.r > 120 && px.g > 120 && px.b > 120 {
                    bright_text_pixels += 1;
                }
            }
        }
        assert!(
            bright_text_pixels > 20,
            "expected visible rendered text glyphs, found only {bright_text_pixels} bright pixels"
        );
    }

    #[test]
    fn render_text_to_pin_image_trims_huge_text_and_rejects_empty() {
        assert!(render_text_to_pin_image("   \r\n\t  ").is_err());

        let huge = "这是一段很长的多行测试文本 Hello World 1234567890。\n".repeat(120);
        let img = render_text_to_pin_image(&huge).expect("render huge text card");
        assert!(img.width <= 640);
        assert!(img.height <= 900);
        assert_eq!(img.bgra.len(), (img.width as usize) * (img.height as usize) * 4);
    }
}
