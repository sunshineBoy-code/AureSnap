//! Full-desktop capture overlay window, interactive selection, annotations,
//! magnifier loupe, and floating toolbar.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::OnceLock;

use windows::core::{s, w};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT,
    WPARAM,
};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage, CREATESTRUCTW,
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, IDC_CROSS, IDC_IBEAM,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, MSG, SW_SHOW, WM_CHAR,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCCREATE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WM_TIMER,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
const CFS_POINT: u32 = 0x0002;

#[repr(C)]
struct CompositionForm {
    dw_style: u32,
    pt_current_pos: POINT,
    rc_area: RECT,
}

type ImmGetContextFn = unsafe extern "system" fn(HWND) -> isize;
type ImmSetCompositionWindowFn =
    unsafe extern "system" fn(isize, *const CompositionForm) -> i32;
type ImmReleaseContextFn = unsafe extern "system" fn(HWND, isize) -> i32;

struct Imm32Api {
    get_context: ImmGetContextFn,
    set_composition_window: ImmSetCompositionWindowFn,
    release_context: ImmReleaseContextFn,
}

fn imm32_api() -> Option<&'static Imm32Api> {
    static API: OnceLock<Option<Imm32Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let hmod = LoadLibraryW(w!("imm32.dll")).ok()?;
        let p_get = GetProcAddress(hmod, s!("ImmGetContext"))?;
        let p_set = GetProcAddress(hmod, s!("ImmSetCompositionWindow"))?;
        let p_rel = GetProcAddress(hmod, s!("ImmReleaseContext"))?;
        Some(Imm32Api {
            get_context: std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                ImmGetContextFn,
            >(p_get),
            set_composition_window: std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                ImmSetCompositionWindowFn,
            >(p_set),
            release_context: std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                ImmReleaseContextFn,
            >(p_rel),
        })
    })
    .as_ref()
}

use crate::annotation::{
    composite_annotations, AnnotationDoc, AnnotationItem, AnnotationKind, AnnotationTool,
};
use crate::config::{self, AppConfig};
use crate::render::d2d::D2DRenderer;
use crate::render::overlay_draw::{
    hit_test_handle, render_overlay, OverlayRenderState, ResizeHandle, ToolbarAction,
    ToolbarLayout, STROKE_PRESETS,
};
use crate::types::{CapturedImage, ColorRgba, PointF, PointI, RectI};
use crate::win_detect::WindowDetector;

const CARET_TIMER_ID: usize = 1;
const CARET_BLINK_MS: u32 = 500;
const HANDLE_HIT_PAD: i32 = 3;
const SCROLL_SELECT_BANNER_HINT: &str = "请框选需要滚动长截图的区域（按 Esc 取消）";

/// Result returned when the capture overlay session finishes.
pub enum OverlayAction {
    Cancelled,
    CopyToClipboard(CapturedImage),
    SaveToFile(CapturedImage),
    PinToScreen {
        image: CapturedImage,
        screen_x: i32,
        screen_y: i32,
    },
    CopyColor(String),
    Ai(CapturedImage),
    Ocr {
        image: CapturedImage,
        auto_translate: bool,
    },
    StartScrollCapture {
        region_screen: RectI,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Selecting { anchor: PointI, moved: bool },
    MovingSelection { start_cursor: PointI, orig_rect: RectI },
    ResizingSelection { handle: ResizeHandle, orig_rect: RectI },
    DrawingAnnotation,
}

struct OverlayController<'a> {
    hwnd: HWND,
    screen: CapturedImage,
    screen_bounds: RectI,
    detector: WindowDetector,
    config: &'a AppConfig,
    renderer: Option<D2DRenderer>,
    bg_bitmap: Option<ID2D1Bitmap>,

    hover_rect: Option<RectI>,
    selection: Option<RectI>,
    cursor: PointI,
    drag_mode: DragMode,
    show_hex: bool,

    toolbar: Option<ToolbarLayout>,
    hovered_button: Option<ToolbarAction>,

    active_tool: AnnotationTool,
    active_color: ColorRgba,
    active_stroke_width: f32,
    doc: AnnotationDoc,
    editing_text: bool,
    caret_visible: bool,

    done: bool,
    result: Option<OverlayAction>,
    scroll_select_mode: bool,
}

impl<'a> OverlayController<'a> {
    fn new(
        screen: CapturedImage,
        detector: WindowDetector,
        config: &'a AppConfig,
        scroll_select_mode: bool,
    ) -> Self {
        let screen_bounds = RectI::new(0, 0, screen.width as i32, screen.height as i32);
        let active_color = ColorRgba::from_hex(&config.default_color).unwrap_or(ColorRgba::RED);
        let active_stroke_width = config.default_stroke_width.clamp(1.0, 24.0);

        let mut pt = POINT::default();
        let initial_cursor = unsafe {
            if GetCursorPos(&mut pt).is_ok() {
                PointI::new(
                    (pt.x - screen.origin_x).clamp(0, screen_bounds.right.saturating_sub(1)),
                    (pt.y - screen.origin_y).clamp(0, screen_bounds.bottom.saturating_sub(1)),
                )
            } else {
                PointI::new(screen_bounds.right / 2, screen_bounds.bottom / 2)
            }
        };

        let mut ctrl = Self {
            hwnd: HWND::default(),
            screen,
            screen_bounds,
            detector,
            config,
            renderer: None,
            bg_bitmap: None,
            hover_rect: None,
            selection: None,
            cursor: initial_cursor,
            drag_mode: DragMode::None,
            show_hex: true,
            toolbar: None,
            hovered_button: None,
            active_tool: AnnotationTool::Select,
            active_color,
            active_stroke_width,
            doc: AnnotationDoc::new(),
            editing_text: false,
            caret_visible: true,
            done: false,
            result: None,
            scroll_select_mode,
        };
        ctrl.update_hover_rect();
        ctrl
    }

    fn init_renderer(&mut self) -> Result<(), String> {
        let renderer = D2DRenderer::new(self.hwnd, self.screen.width, self.screen.height)?;
        let bg_bitmap = renderer.create_bitmap_from_bgra(&self.screen)?;
        self.renderer = Some(renderer);
        self.bg_bitmap = Some(bg_bitmap);
        Ok(())
    }

    fn invalidate(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, false);
            }
        }
    }

    fn finish(&mut self, action: OverlayAction) {
        self.result = Some(action);
        self.done = true;
    }

    fn update_hover_rect(&mut self) {
        if self.selection.is_some() {
            self.hover_rect = None;
            return;
        }
        let vx = self.screen.origin_x.saturating_add(self.cursor.x);
        let vy = self.screen.origin_y.saturating_add(self.cursor.y);
        self.hover_rect = self.detector.hit_test(vx, vy).and_then(|r| {
            let local = RectI::new(
                r.left.saturating_sub(self.screen.origin_x),
                r.top.saturating_sub(self.screen.origin_y),
                r.right.saturating_sub(self.screen.origin_x),
                r.bottom.saturating_sub(self.screen.origin_y),
            )
            .clamp_to(&self.screen_bounds);
            if local.is_empty() {
                None
            } else {
                Some(local)
            }
        });
    }

    fn sync_toolbar(&mut self) {
        if self.scroll_select_mode {
            self.toolbar = None;
            self.hovered_button = None;
            return;
        }
        self.toolbar = self
            .selection
            .filter(|r| !r.is_empty())
            .map(|sel| ToolbarLayout::compute(sel, self.screen_bounds));
        self.hovered_button = self
            .toolbar
            .as_ref()
            .and_then(|tb| tb.hit_test(self.cursor.x, self.cursor.y));
    }

    fn selection_screen_rect(&self) -> Option<RectI> {
        let sel = self.selection?;
        local_rect_to_virtual_screen(
            sel,
            self.screen.origin_x,
            self.screen.origin_y,
            self.screen_bounds,
        )
    }

    fn commit_text_if_editing(&mut self) {
        if !self.editing_text {
            return;
        }
        let is_empty = matches!(
            self.doc.active().map(|a| &a.kind),
            Some(AnnotationKind::Text { text, .. }) if text.is_empty()
        );
        if is_empty {
            self.doc.cancel_active();
        } else {
            self.doc.commit_active();
        }
        self.editing_text = false;
    }

    fn cancel_text_if_editing(&mut self) {
        if self.editing_text {
            self.doc.cancel_active();
            self.editing_text = false;
        }
    }

    fn update_ime_position(&mut self) {
        if !self.editing_text || self.hwnd.0.is_null() {
            return;
        }
        let Some((pos, text, font_size)) = self.doc.active().and_then(|item| match &item.kind {
            AnnotationKind::Text {
                pos,
                text,
                font_size,
            } => Some((*pos, text.clone(), *font_size)),
            _ => None,
        }) else {
            return;
        };

        let tw = if text.is_empty() {
            0.0
        } else if let Some(renderer) = self.renderer.as_mut() {
            renderer
                .annotation_text_format(font_size)
                .map(|fmt| renderer.measure_text(&text, &fmt, 2000.0, 2000.0).0)
                .unwrap_or(0.0)
        } else {
            0.0
        };

        let x = (pos.x + tw)
            .round()
            .clamp(0.0, self.screen_bounds.right.saturating_sub(1) as f32) as i32;
        let y = (pos.y + font_size)
            .round()
            .clamp(0.0, self.screen_bounds.bottom.saturating_sub(1) as f32) as i32;

        if let Some(imm) = imm32_api() {
            unsafe {
                let himc = (imm.get_context)(self.hwnd);
                if himc != 0 {
                    let cf = CompositionForm {
                        dw_style: CFS_POINT,
                        pt_current_pos: POINT { x, y },
                        rc_area: RECT::default(),
                    };
                    let _ = (imm.set_composition_window)(himc, &cf);
                    let _ = (imm.release_context)(self.hwnd, himc);
                }
            }
        }
    }

    fn update_active_annotation_point(&mut self, pf: PointF, shift_held: bool) {
        if let Some(active) = self.doc.active_mut() {
            match &mut active.kind {
                AnnotationKind::Rect { start, end } | AnnotationKind::Ellipse { start, end } => {
                    *end = if shift_held {
                        constrain_to_square(*start, pf)
                    } else {
                        pf
                    };
                }
                AnnotationKind::Line { start, end } | AnnotationKind::Arrow { start, end } => {
                    *end = if shift_held {
                        constrain_angle_45(*start, pf)
                    } else {
                        pf
                    };
                }
                AnnotationKind::Brush { points }
                | AnnotationKind::Highlighter { points }
                | AnnotationKind::Mosaic { points, .. } => {
                    let should_push = points.last().is_none_or(|last| {
                        let dx = pf.x - last.x;
                        let dy = pf.y - last.y;
                        dx * dx + dy * dy >= 2.25
                    });
                    if should_push {
                        points.push(pf);
                    }
                }
                AnnotationKind::Text { .. } | AnnotationKind::StepNumber { .. } => {}
            }
        }
    }

    fn finalize_image(&mut self) -> Option<(CapturedImage, i32, i32)> {
        self.commit_text_if_editing();
        let sel = self.selection?.normalized().clamp_to(&self.screen_bounds);
        if sel.is_empty() {
            return None;
        }
        let cropped = self.screen.crop(sel)?;
        let composited =
            composite_annotations(&cropped, &self.doc, sel.left as f32, sel.top as f32);
        let sx = self.screen.origin_x.saturating_add(sel.left);
        let sy = self.screen.origin_y.saturating_add(sel.top);
        Some((composited, sx, sy))
    }

    fn handle_toolbar_click(&mut self, action: ToolbarAction) {
        self.commit_text_if_editing();
        match action {
            ToolbarAction::Tool(tool) => {
                if self.active_tool == tool {
                    self.active_tool = AnnotationTool::Select;
                } else {
                    self.active_tool = tool;
                }
            }
            ToolbarAction::Color(idx) => {
                if let Some(&color) = ColorRgba::PALETTE.get(idx) {
                    self.active_color = color;
                }
            }
            ToolbarAction::StrokeWidth => {
                // Cycle S -> M -> L -> S
                let next_idx = STROKE_PRESETS
                    .iter()
                    .position(|&w| (w - self.active_stroke_width).abs() < 0.75)
                    .map(|i| (i + 1) % STROKE_PRESETS.len())
                    .unwrap_or(1);
                self.active_stroke_width = STROKE_PRESETS[next_idx];
            }
            ToolbarAction::Undo => {
                self.doc.undo();
            }
            ToolbarAction::Redo => {
                self.doc.redo();
            }
            ToolbarAction::Ai => {
                if let Some((image, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::Ai(image));
                }
            }
            ToolbarAction::Ocr => {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::Ocr {
                        image: img,
                        auto_translate: false,
                    });
                }
            }
            ToolbarAction::Translate => {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::Ocr {
                        image: img,
                        auto_translate: true,
                    });
                }
            }
            ToolbarAction::ScrollCapture => {
                if let Some(region_screen) = self.selection_screen_rect() {
                    self.finish(OverlayAction::StartScrollCapture { region_screen });
                }
            }
            ToolbarAction::Save => {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::SaveToFile(img));
                }
            }
            ToolbarAction::Pin => {
                if let Some((img, screen_x, screen_y)) = self.finalize_image() {
                    self.finish(OverlayAction::PinToScreen {
                        image: img,
                        screen_x,
                        screen_y,
                    });
                }
            }
            ToolbarAction::Copy => {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::CopyToClipboard(img));
                }
            }
            ToolbarAction::Close => {
                self.finish(OverlayAction::Cancelled);
            }
        }
        self.invalidate();
    }

    fn on_lbutton_down(&mut self, pt: PointI) {
        self.cursor = pt;

        // 1. Check toolbar hit first when selection is active.
        if let Some(tb) = &self.toolbar {
            if let Some(action) = tb.hit_test(pt.x, pt.y) {
                self.handle_toolbar_click(action);
                return;
            }
            if tb.contains(pt.x, pt.y) {
                return;
            }
        }

        // 2. If we have an active selection:
        if let Some(sel) = self.selection {
            // Check resize handles first (allowed in any tool except while actively typing? Always commit text first).
            if let Some(handle) = hit_test_handle(sel, pt.x, pt.y, HANDLE_HIT_PAD) {
                self.commit_text_if_editing();
                self.drag_mode = DragMode::ResizingSelection {
                    handle,
                    orig_rect: sel,
                };
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate();
                return;
            }

            // Inside selection:
            if sel.contains(pt.x, pt.y) {
                if self.active_tool == AnnotationTool::Select {
                    self.commit_text_if_editing();
                    self.drag_mode = DragMode::MovingSelection {
                        start_cursor: pt,
                        orig_rect: sel,
                    };
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                } else {
                    self.begin_annotation_at(pt);
                }
                self.invalidate();
                return;
            }

            // Clicked outside selection: commit text if editing.
            self.commit_text_if_editing();
            self.invalidate();
            return;
        }

        // 3. No selection yet: begin drag-select (or click-to-select hover window on up).
        self.drag_mode = DragMode::Selecting {
            anchor: pt,
            moved: false,
        };
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate();
    }

    fn begin_annotation_at(&mut self, pt: PointI) {
        self.commit_text_if_editing();
        let pf = PointF::new(pt.x as f32, pt.y as f32);

        match self.active_tool {
            AnnotationTool::Select => {}
            AnnotationTool::Rect => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Rect { start: pf, end: pf },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::Ellipse => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Ellipse { start: pf, end: pf },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::Line => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Line { start: pf, end: pf },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::Arrow => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Arrow { start: pf, end: pf },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::Brush => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Brush { points: vec![pf] },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::Highlighter => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Highlighter { points: vec![pf] },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::Mosaic => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Mosaic {
                        points: vec![pf],
                        block_size: self.config.mosaic_block_size.max(2),
                    },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.drag_mode = DragMode::DrawingAnnotation;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            AnnotationTool::StepNumber => {
                let number = self.doc.next_step_number();
                self.doc.push(AnnotationItem {
                    kind: AnnotationKind::StepNumber {
                        pos: pf,
                        number,
                        radius: 13.0,
                    },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
            }
            AnnotationTool::Text => {
                self.doc.begin_item(AnnotationItem {
                    kind: AnnotationKind::Text {
                        pos: pf,
                        text: String::new(),
                        font_size: self.config.default_font_size.clamp(10.0, 96.0),
                    },
                    color: self.active_color,
                    stroke_width: self.active_stroke_width,
                });
                self.editing_text = true;
                self.caret_visible = true;
                self.update_ime_position();
            }
        }
    }

    fn on_mouse_move(&mut self, pt: PointI) {
        let clamped = PointI::new(
            pt.x.clamp(0, self.screen_bounds.right.saturating_sub(1)),
            pt.y.clamp(0, self.screen_bounds.bottom.saturating_sub(1)),
        );
        self.cursor = clamped;

        match self.drag_mode {
            DragMode::None => {
                if self.selection.is_none() {
                    self.update_hover_rect();
                } else {
                    self.hovered_button = self
                        .toolbar
                        .as_ref()
                        .and_then(|tb| tb.hit_test(clamped.x, clamped.y));
                }
            }
            DragMode::Selecting { anchor, moved } => {
                let dx = (clamped.x - anchor.x).abs();
                let dy = (clamped.y - anchor.y).abs();
                let now_moved = moved || dx >= 3 || dy >= 3;
                self.drag_mode = DragMode::Selecting {
                    anchor,
                    moved: now_moved,
                };
                if now_moved {
                    let r = RectI::new(anchor.x, anchor.y, clamped.x, clamped.y)
                        .normalized()
                        .clamp_to(&self.screen_bounds);
                    self.selection = if r.is_empty() { None } else { Some(r) };
                }
            }
            DragMode::MovingSelection {
                start_cursor,
                orig_rect,
            } => {
                let dx = clamped.x - start_cursor.x;
                let dy = clamped.y - start_cursor.y;
                self.selection = Some(move_rect_clamped(orig_rect, dx, dy, self.screen_bounds));
                self.sync_toolbar();
            }
            DragMode::ResizingSelection { handle, orig_rect } => {
                self.selection = Some(resize_rect_clamped(
                    orig_rect,
                    handle,
                    clamped,
                    self.screen_bounds,
                ));
                self.sync_toolbar();
            }
            DragMode::DrawingAnnotation => {
                let pf = PointF::new(clamped.x as f32, clamped.y as f32);
                let shift_held = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                self.update_active_annotation_point(pf, shift_held);
            }
        }

        self.invalidate();
    }

    fn on_lbutton_up(&mut self, pt: PointI) {
        self.cursor = PointI::new(
            pt.x.clamp(0, self.screen_bounds.right.saturating_sub(1)),
            pt.y.clamp(0, self.screen_bounds.bottom.saturating_sub(1)),
        );

        let mode = self.drag_mode;
        self.drag_mode = DragMode::None;
        if mode != DragMode::None {
            unsafe {
                let _ = ReleaseCapture();
            }
        }

        match mode {
            DragMode::Selecting { moved, .. } => {
                if !moved {
                    // Single click selects the hover-detected window.
                    if let Some(hr) = self.hover_rect {
                        if !hr.is_empty() {
                            self.selection = Some(hr);
                        }
                    }
                } else if let Some(sel) = self.selection {
                    if sel.width() < 2 || sel.height() < 2 {
                        self.selection = None;
                    }
                }
                self.sync_toolbar();
                if self.scroll_select_mode {
                    if let Some(region_screen) = self.selection_screen_rect() {
                        self.finish(OverlayAction::StartScrollCapture { region_screen });
                    }
                }
            }
            DragMode::MovingSelection { .. } | DragMode::ResizingSelection { .. } => {
                self.sync_toolbar();
            }
            DragMode::DrawingAnnotation => {
                self.doc.commit_active();
            }
            DragMode::None => {}
        }

        self.invalidate();
    }

    fn on_lbutton_dblclk(&mut self, pt: PointI) {
        if self.scroll_select_mode {
            return;
        }
        if let Some(tb) = &self.toolbar {
            if tb.contains(pt.x, pt.y) {
                return;
            }
        }
        if let Some(sel) = self.selection {
            if sel.contains(pt.x, pt.y) {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::CopyToClipboard(img));
                }
            }
        }
    }

    fn on_rbutton_up(&mut self) {
        if self.scroll_select_mode {
            self.finish(OverlayAction::Cancelled);
            return;
        }
        if self.editing_text {
            self.cancel_text_if_editing();
            self.invalidate();
            return;
        }
        if self.selection.is_some() {
            self.selection = None;
            self.toolbar = None;
            self.hovered_button = None;
            self.active_tool = AnnotationTool::Select;
            self.doc.clear();
            self.update_hover_rect();
            self.invalidate();
        } else {
            self.finish(OverlayAction::Cancelled);
        }
    }

    fn try_copy_color(&mut self, vk_u32: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
        if self.editing_text || self.scroll_select_mode {
            return false;
        }
        let spec = &self.config.copy_color_hotkey;
        // Shift switches the magnifier format and may still be held when C is pressed.
        let format_shift = self.selection.is_none() && shift && !ctrl && !alt
            && config::matches_hotkey(spec, vk_u32, false, false, false);
        if format_shift || config::matches_hotkey(spec, vk_u32, ctrl, shift, alt) {
            let c = self
                .screen
                .sample_pixel(self.cursor.x, self.cursor.y)
                .unwrap_or(ColorRgba::BLACK);
            let text = if self.show_hex {
                c.to_hex()
            } else {
                c.to_rgb_string()
            };
            self.finish(OverlayAction::CopyColor(text));
            return true;
        }
        false
    }

    fn on_key_down(&mut self, vk: VIRTUAL_KEY, lparam: LPARAM) -> bool {
        let is_repeat = (lparam.0 & (1 << 30)) != 0;
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
        let vk_u32 = vk.0 as u32;

        if self.editing_text {
            match vk {
                VK_ESCAPE => {
                    self.cancel_text_if_editing();
                    self.invalidate();
                    return true;
                }
                VK_RETURN => {
                    self.commit_text_if_editing();
                    self.invalidate();
                    return true;
                }
                _ => return false,
            }
        }

        if vk == VK_ESCAPE {
            if self.doc.active().is_some() {
                self.doc.cancel_active();
                self.invalidate();
            } else {
                self.finish(OverlayAction::Cancelled);
            }
            return true;
        }

        if vk == VK_SHIFT {
            if self.drag_mode == DragMode::DrawingAnnotation {
                let pf = PointF::new(self.cursor.x as f32, self.cursor.y as f32);
                self.update_active_annotation_point(pf, true);
                self.invalidate();
            } else if !is_repeat {
                self.show_hex = !self.show_hex;
                self.invalidate();
            }
            return true;
        }

        if self.scroll_select_mode {
            if vk == VK_RETURN {
                let chosen = self.selection.or(self.hover_rect).and_then(|r| {
                    local_rect_to_virtual_screen(
                        r,
                        self.screen.origin_x,
                        self.screen.origin_y,
                        self.screen_bounds,
                    )
                });
                if let Some(region_screen) = chosen {
                    self.finish(OverlayAction::StartScrollCapture { region_screen });
                }
                return true;
            }
            return false;
        }

        if config::matches_hotkey(&self.config.undo_hotkey, vk_u32, ctrl, shift, alt) {
            self.doc.undo();
            self.invalidate();
            return true;
        }
        if config::matches_hotkey(&self.config.redo_hotkey, vk_u32, ctrl, shift, alt) {
            self.doc.redo();
            self.invalidate();
            return true;
        }
        if config::matches_hotkey(&self.config.overlay_copy_hotkey, vk_u32, ctrl, shift, alt) {
            if let Some((img, _, _)) = self.finalize_image() {
                self.finish(OverlayAction::CopyToClipboard(img));
            }
            return true;
        }
        if config::matches_hotkey(&self.config.overlay_save_hotkey, vk_u32, ctrl, shift, alt) {
            if let Some((img, _, _)) = self.finalize_image() {
                self.finish(OverlayAction::SaveToFile(img));
            }
            return true;
        }
        if config::matches_hotkey(&self.config.overlay_pin_hotkey, vk_u32, ctrl, shift, alt) {
            if let Some((img, screen_x, screen_y)) = self.finalize_image() {
                self.finish(OverlayAction::PinToScreen {
                    image: img,
                    screen_x,
                    screen_y,
                });
            }
            return true;
        }
        if self.try_copy_color(vk_u32, ctrl, shift, alt) {
            return true;
        }

        if self.selection.is_some() {
            if config::matches_hotkey(&self.config.ocr_hotkey, vk_u32, ctrl, shift, alt) {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::Ocr {
                        image: img,
                        auto_translate: false,
                    });
                }
                return true;
            }
            if config::matches_hotkey(&self.config.translate_hotkey, vk_u32, ctrl, shift, alt) {
                if let Some((img, _, _)) = self.finalize_image() {
                    self.finish(OverlayAction::Ocr {
                        image: img,
                        auto_translate: true,
                    });
                }
                return true;
            }
            if config::matches_hotkey(&self.config.overlay_scroll_hotkey, vk_u32, ctrl, shift, alt)
            {
                if let Some(region_screen) = self.selection_screen_rect() {
                    self.finish(OverlayAction::StartScrollCapture { region_screen });
                }
                return true;
            }
        }

        if vk == VK_RETURN && !ctrl && !alt {
            if let Some((img, _, _)) = self.finalize_image() {
                self.finish(OverlayAction::CopyToClipboard(img));
            }
            return true;
        }

        // Arrow-key 1px (or Shift+Arrow 10px) selection nudge.
        if !ctrl && !alt {
            let step = if shift { 10 } else { 1 };
            let delta = match vk {
                VK_LEFT => Some((-step, 0)),
                VK_RIGHT => Some((step, 0)),
                VK_UP => Some((0, -step)),
                VK_DOWN => Some((0, step)),
                _ => None,
            };
            if let (Some((dx, dy)), Some(sel)) = (delta, self.selection) {
                self.selection = Some(move_rect_clamped(sel, dx, dy, self.screen_bounds));
                self.sync_toolbar();
                self.invalidate();
                return true;
            }
        }

        false
    }

    fn on_key_up(&mut self, vk: VIRTUAL_KEY) {
        if vk == VK_SHIFT && self.drag_mode == DragMode::DrawingAnnotation {
            let pf = PointF::new(self.cursor.x as f32, self.cursor.y as f32);
            self.update_active_annotation_point(pf, false);
            self.invalidate();
        }
    }

    fn on_char(&mut self, ch_code: u32) {
        if !self.editing_text {
            return;
        }
        let Some(ch) = char::from_u32(ch_code) else {
            return;
        };
        match ch {
            '\r' | '\n' => {
                self.commit_text_if_editing();
            }
            '\x1b' => {
                self.cancel_text_if_editing();
            }
            '\x08' => {
                if let Some(active) = self.doc.active_mut() {
                    if let AnnotationKind::Text { text, .. } = &mut active.kind {
                        text.pop();
                    }
                }
            }
            c if !c.is_control() => {
                if let Some(active) = self.doc.active_mut() {
                    if let AnnotationKind::Text { text, .. } = &mut active.kind {
                        text.push(c);
                    }
                }
            }
            _ => {}
        }
        self.caret_visible = true;
        self.update_ime_position();
        self.invalidate();
    }

    fn on_paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            let _ = BeginPaint(self.hwnd, &mut ps);
        }

        let show_magnifier = self.selection.is_none()
            || matches!(
                self.drag_mode,
                DragMode::Selecting { .. } | DragMode::ResizingSelection { .. }
            );
        let show_toolbar = !self.scroll_select_mode
            && self.selection.is_some()
            && !matches!(
                self.drag_mode,
                DragMode::Selecting { .. }
                    | DragMode::MovingSelection { .. }
                    | DragMode::ResizingSelection { .. }
            );
        let top_banner = if self.scroll_select_mode {
            Some(SCROLL_SELECT_BANNER_HINT)
        } else {
            None
        };

        let needs_recreate = if let (Some(renderer), Some(bg_bitmap)) =
            (self.renderer.as_mut(), self.bg_bitmap.as_ref())
        {
            let state = OverlayRenderState {
                screen: &self.screen,
                bg_bitmap,
                config: self.config,
                hover_rect: self.hover_rect,
                selection: self.selection,
                cursor: self.cursor,
                show_magnifier,
                show_hex: self.show_hex,
                show_toolbar,
                toolbar: self.toolbar.as_ref(),
                hovered_button: self.hovered_button,
                active_tool: self.active_tool,
                active_color: self.active_color,
                active_stroke_width: self.active_stroke_width,
                doc: &self.doc,
                editing_text: self.editing_text,
                caret_visible: self.caret_visible,
                top_banner,
            };
            render_overlay(renderer, &state).is_err()
        } else {
            false
        };

        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }

        if needs_recreate {
            self.renderer = None;
            self.bg_bitmap = None;
            if self.init_renderer().is_ok() {
                self.invalidate();
            }
        }
    }

    fn update_cursor_shape(&self) {
        let cursor_id = if let Some(tb) = &self.toolbar {
            if tb.contains(self.cursor.x, self.cursor.y) {
                IDC_ARROW
            } else {
                self.cursor_for_selection()
            }
        } else {
            self.cursor_for_selection()
        };

        unsafe {
            if let Ok(hcur) = LoadCursorW(None, cursor_id) {
                SetCursor(hcur);
            }
        }
    }

    fn cursor_for_selection(&self) -> windows::core::PCWSTR {
        if let Some(sel) = self.selection {
            if let Some(handle) = hit_test_handle(sel, self.cursor.x, self.cursor.y, HANDLE_HIT_PAD)
            {
                return match handle {
                    ResizeHandle::TopLeft | ResizeHandle::BottomRight => IDC_SIZENWSE,
                    ResizeHandle::TopRight | ResizeHandle::BottomLeft => IDC_SIZENESW,
                    ResizeHandle::Top | ResizeHandle::Bottom => IDC_SIZENS,
                    ResizeHandle::Left | ResizeHandle::Right => IDC_SIZEWE,
                };
            }
            if sel.contains(self.cursor.x, self.cursor.y) {
                return match self.active_tool {
                    AnnotationTool::Select => IDC_SIZEALL,
                    AnnotationTool::Text => IDC_IBEAM,
                    _ => IDC_CROSS,
                };
            }
        }
        IDC_CROSS
    }
}

/// Runs the full-virtual-screen capture overlay modal loop and returns the user's
/// completed `OverlayAction`.
pub fn run_capture_overlay(
    screen: CapturedImage,
    detector: WindowDetector,
    config: &AppConfig,
) -> Result<OverlayAction, String> {
    run_overlay_internal(screen, detector, config, false)
}

/// Runs the capture overlay in scroll-region selection mode and returns the chosen
/// rectangle in virtual-screen coordinates (or `None` if cancelled).
pub fn run_scroll_region_selector(
    screen: CapturedImage,
    detector: WindowDetector,
    config: &AppConfig,
) -> Result<Option<RectI>, String> {
    match run_overlay_internal(screen, detector, config, true)? {
        OverlayAction::StartScrollCapture { region_screen } => Ok(Some(region_screen)),
        _ => Ok(None),
    }
}

fn run_overlay_internal(
    screen: CapturedImage,
    detector: WindowDetector,
    config: &AppConfig,
    scroll_select_mode: bool,
) -> Result<OverlayAction, String> {
    if screen.width == 0 || screen.height == 0 {
        return Err("cannot run capture overlay on empty screen image".to_string());
    }

    let hmodule = unsafe {
        GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?
    };
    let hinstance = HINSTANCE::from(hmodule);
    let class_name = w!("JietuCaptureOverlayClass");

    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW failed: {err:?}"));
            }
        }
    }

    let origin_x = screen.origin_x;
    let origin_y = screen.origin_y;
    let width = screen.width as i32;
    let height = screen.height as i32;

    let ctrl_ptr = Box::into_raw(Box::new(RefCell::new(OverlayController::new(
        screen,
        detector,
        config,
        scroll_select_mode,
    ))));
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("jietu capture overlay"),
            WS_POPUP | WS_VISIBLE,
            origin_x,
            origin_y,
            width,
            height,
            None,
            None,
            hinstance,
            Some(ctrl_ptr as *const c_void),
        )
    } {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                drop(Box::from_raw(ctrl_ptr));
            }
            return Err(format!("CreateWindowExW failed: {e}"));
        }
    };

    let init_res = {
        let mut ctrl = unsafe { (*ctrl_ptr).borrow_mut() };
        ctrl.hwnd = hwnd;
        ctrl.init_renderer()
    };
    if let Err(e) = init_res {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(ctrl_ptr));
        }
        return Err(e);
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        SetTimer(hwnd, CARET_TIMER_ID, CARET_BLINK_MS, None);
        (*ctrl_ptr).borrow().invalidate();
    }

    let mut msg = MSG::default();
    loop {
        if unsafe { (*ctrl_ptr).borrow().done } {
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
        unsafe {
            // Recover the original key before TranslateMessage hands it to the IME.
            if msg.hwnd == hwnd && msg.message == WM_KEYDOWN
                && msg.wParam.0 == windows::Win32::UI::Input::KeyboardAndMouse::VK_PROCESSKEY.0 as usize
            {
                let key = windows::Win32::UI::Input::Ime::ImmGetVirtualKey(hwnd);
                if (*ctrl_ptr).borrow_mut().try_copy_color(
                    key,
                    GetKeyState(VK_CONTROL.0 as i32) < 0,
                    GetKeyState(VK_SHIFT.0 as i32) < 0,
                    GetKeyState(VK_MENU.0 as i32) < 0,
                ) {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        let _ = KillTimer(hwnd, CARET_TIMER_ID);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }

    let controller = unsafe { Box::from_raw(ctrl_ptr) }.into_inner();
    Ok(controller.result.unwrap_or(OverlayAction::Cancelled))
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<OverlayController<'_>>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_paint();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Ok(ctrl) = cell.try_borrow() {
                ctrl.update_cursor_shape();
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_mouse_move(lparam_point(lparam));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_lbutton_down(lparam_point(lparam));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_lbutton_up(lparam_point(lparam));
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_lbutton_dblclk(lparam_point(lparam));
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_rbutton_up();
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let handled = if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_key_down(VIRTUAL_KEY(wparam.0 as u16), lparam)
            } else {
                false
            };
            if handled || msg == WM_KEYDOWN {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_KEYUP => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_key_up(VIRTUAL_KEY(wparam.0 as u16));
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.update_ime_position();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CHAR => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.on_char(wparam.0 as u32);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == CARET_TIMER_ID {
                if let Ok(mut ctrl) = cell.try_borrow_mut() {
                    if ctrl.editing_text {
                        ctrl.caret_visible = !ctrl.caret_visible;
                        ctrl.invalidate();
                    }
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[inline]
fn lparam_point(lparam: LPARAM) -> PointI {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    PointI::new(x, y)
}

/// Converts a local overlay selection rectangle into virtual-screen coordinates,
/// clamping to `screen_bounds` and returning `None` if empty.
fn local_rect_to_virtual_screen(
    local: RectI,
    origin_x: i32,
    origin_y: i32,
    screen_bounds: RectI,
) -> Option<RectI> {
    let clamped = local.normalized().clamp_to(&screen_bounds);
    if clamped.is_empty() {
        return None;
    }
    Some(RectI::new(
        origin_x.saturating_add(clamped.left),
        origin_y.saturating_add(clamped.top),
        origin_x.saturating_add(clamped.right),
        origin_y.saturating_add(clamped.bottom),
    ))
}

/// Constrains `(start, end)` so `|end.x - start.x| == |end.y - start.y|` (square / circle),
/// preserving the quadrant direction of the drag.
fn constrain_to_square(start: PointF, end: PointF) -> PointF {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let side = dx.abs().max(dy.abs());
    if side < 1e-6 {
        return start;
    }
    let sx = if dx < 0.0 { -1.0 } else { 1.0 };
    let sy = if dy < 0.0 { -1.0 } else { 1.0 };
    PointF::new(start.x + sx * side, start.y + sy * side)
}

/// Snaps the segment `(start, end)` to the nearest 45° angle increment while preserving length.
fn constrain_angle_45(start: PointF, end: PointF) -> PointF {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = dx.hypot(dy);
    if len < 1e-6 {
        return start;
    }
    let step = std::f32::consts::FRAC_PI_4;
    let snapped = (dy.atan2(dx) / step).round() * step;
    PointF::new(start.x + len * snapped.cos(), start.y + len * snapped.sin())
}

/// Moves `rect` by `(dx, dy)` while preserving its width and height and keeping
/// it completely inside `bounds`.
fn move_rect_clamped(rect: RectI, dx: i32, dy: i32, bounds: RectI) -> RectI {
    let r = rect.normalized();
    let w = r.width().min(bounds.width());
    let h = r.height().min(bounds.height());
    let max_left = (bounds.right - w).max(bounds.left);
    let max_top = (bounds.bottom - h).max(bounds.top);
    let left = (r.left.saturating_add(dx)).clamp(bounds.left, max_left);
    let top = (r.top.saturating_add(dy)).clamp(bounds.top, max_top);
    RectI::from_xywh(left, top, w, h)
}

/// Resizes `orig` by dragging `handle` to `cursor`, normalizing and clamping to `bounds`
/// with a minimum 1x1 size.
fn resize_rect_clamped(
    orig: RectI,
    handle: ResizeHandle,
    cursor: PointI,
    bounds: RectI,
) -> RectI {
    let mut r = orig.normalized();
    match handle {
        ResizeHandle::TopLeft => {
            r.left = cursor.x;
            r.top = cursor.y;
        }
        ResizeHandle::Top => {
            r.top = cursor.y;
        }
        ResizeHandle::TopRight => {
            r.right = cursor.x;
            r.top = cursor.y;
        }
        ResizeHandle::Right => {
            r.right = cursor.x;
        }
        ResizeHandle::BottomRight => {
            r.right = cursor.x;
            r.bottom = cursor.y;
        }
        ResizeHandle::Bottom => {
            r.bottom = cursor.y;
        }
        ResizeHandle::BottomLeft => {
            r.left = cursor.x;
            r.bottom = cursor.y;
        }
        ResizeHandle::Left => {
            r.left = cursor.x;
        }
    }
    let mut out = r.normalized().clamp_to(&bounds);
    if out.width() < 1 {
        if out.right < bounds.right {
            out.right = out.left + 1;
        } else {
            out.left = (out.right - 1).max(bounds.left);
        }
    }
    if out.height() < 1 {
        if out.bottom < bounds.bottom {
            out.bottom = out.top + 1;
        } else {
            out.top = (out.bottom - 1).max(bounds.top);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_hover_color_without_selection() {
        let cfg = AppConfig::default();
        let screen = CapturedImage {
            origin_x: -100,
            origin_y: 10,
            width: 1,
            height: 1,
            bgra: vec![56, 34, 12, 255],
        };
        let c = u32::from(b'C');
        for (hex, shift, expected) in [
            (true, false, "#0C2238"),
            (false, false, "12, 34, 56"),
            (false, true, "12, 34, 56"),
        ] {
            let mut overlay = OverlayController::new(
                screen.clone(), WindowDetector::from_rects(vec![]), &cfg, false,
            );
            overlay.show_hex = hex;
            assert!(overlay.selection.is_none());
            assert!(!overlay.try_copy_color(c, true, shift, false));
            assert!(overlay.try_copy_color(c, false, shift, false));
            assert!(matches!(overlay.result, Some(OverlayAction::CopyColor(v)) if v == expected));
        }
    }

    #[test]
    fn color_copy_respects_custom_binding_and_edit_mode() {
        let cfg = AppConfig { copy_color_hotkey: "Alt+C".into(), ..Default::default() };
        let screen = CapturedImage {
            origin_x: 0, origin_y: 0, width: 1, height: 1, bgra: vec![0; 4],
        };
        let mut overlay = OverlayController::new(
            screen, WindowDetector::from_rects(vec![]), &cfg, false,
        );
        let c = u32::from(b'C');
        assert!(!overlay.try_copy_color(c, false, false, false));
        overlay.editing_text = true;
        assert!(!overlay.try_copy_color(c, false, false, true));
        overlay.editing_text = false;
        assert!(overlay.try_copy_color(c, false, false, true));
    }

    #[test]
    fn move_rect_clamped_preserves_size_at_edges() {
        let bounds = RectI::new(0, 0, 1920, 1080);
        let r = RectI::new(100, 100, 300, 250);

        // Normal move
        assert_eq!(move_rect_clamped(r, 10, -20, bounds), RectI::new(110, 80, 310, 230));

        // Clamp past top-left
        let tl = move_rect_clamped(r, -500, -500, bounds);
        assert_eq!(tl, RectI::new(0, 0, 200, 150));

        // Clamp past bottom-right
        let br = move_rect_clamped(r, 5000, 5000, bounds);
        assert_eq!(br, RectI::new(1720, 930, 1920, 1080));
    }

    #[test]
    fn resize_rect_clamped_handles_flips_and_bounds() {
        let bounds = RectI::new(0, 0, 1000, 800);
        let orig = RectI::new(100, 100, 300, 300);

        // Standard bottom-right expansion
        assert_eq!(
            resize_rect_clamped(orig, ResizeHandle::BottomRight, PointI::new(450, 420), bounds),
            RectI::new(100, 100, 450, 420)
        );

        // Flipping TopLeft past BottomRight normalizes cleanly
        assert_eq!(
            resize_rect_clamped(orig, ResizeHandle::TopLeft, PointI::new(400, 500), bounds),
            RectI::new(300, 300, 400, 500)
        );

        // Zero-width collapse clamps to at least 1px wide
        let thin = resize_rect_clamped(orig, ResizeHandle::Left, PointI::new(300, 200), bounds);
        assert_eq!(thin.width(), 1);
        assert_eq!(thin.height(), 200);
    }

    #[test]
    fn shift_constrain_to_square_preserves_quadrant_and_equal_sides() {
        let start = PointF::new(100.0, 100.0);

        // +x, +y quadrant (wider than tall)
        let q1 = constrain_to_square(start, PointF::new(160.0, 125.0));
        assert_eq!(q1, PointF::new(160.0, 160.0));

        // -x, -y quadrant (taller than wide)
        let q3 = constrain_to_square(start, PointF::new(80.0, 30.0));
        assert_eq!(q3, PointF::new(30.0, 30.0));

        // +x, -y quadrant
        let q2 = constrain_to_square(start, PointF::new(140.0, 20.0));
        assert_eq!(q2, PointF::new(180.0, 20.0));

        // -x, +y quadrant
        let q4 = constrain_to_square(start, PointF::new(50.0, 110.0));
        assert_eq!(q4, PointF::new(50.0, 150.0));

        // Zero-length drag returns start
        assert_eq!(constrain_to_square(start, start), start);
    }

    #[test]
    fn shift_constrain_angle_45_snaps_all_octants() {
        let start = PointF::new(50.0, 50.0);

        // Near 0° -> horizontal right
        let e0 = constrain_angle_45(start, PointF::new(150.0, 62.0));
        assert!((e0.y - start.y).abs() < 1e-4);
        assert!(e0.x > start.x);

        // Near 45° -> diagonal down-right (dx == dy)
        let e45 = constrain_angle_45(start, PointF::new(150.0, 130.0));
        assert!(((e45.x - start.x) - (e45.y - start.y)).abs() < 1e-4);
        assert!(e45.x > start.x && e45.y > start.y);

        // Near 90° -> vertical down
        let e90 = constrain_angle_45(start, PointF::new(58.0, 160.0));
        assert!((e90.x - start.x).abs() < 1e-4);
        assert!(e90.y > start.y);

        // Near 180° -> horizontal left
        let e180 = constrain_angle_45(start, PointF::new(-40.0, 55.0));
        assert!((e180.y - start.y).abs() < 1e-4);
        assert!(e180.x < start.x);

        // Near -135° -> diagonal up-left (dx == dy < 0)
        let em135 = constrain_angle_45(start, PointF::new(-20.0, -35.0));
        assert!(((em135.x - start.x) - (em135.y - start.y)).abs() < 1e-4);
        assert!(em135.x < start.x && em135.y < start.y);

        // Near -90° -> vertical up
        let em90 = constrain_angle_45(start, PointF::new(45.0, -60.0));
        assert!((em90.x - start.x).abs() < 1e-4);
        assert!(em90.y < start.y);

        // Zero-length drag returns start
        assert_eq!(constrain_angle_45(start, start), start);
    }

    #[test]
    fn imm32_dynamic_api_resolves_on_windows() {
        assert!(imm32_api().is_some());
    }

    #[test]
    fn local_rect_to_virtual_screen_handles_negative_origin_and_empty() {
        let bounds = RectI::new(0, 0, 3840, 1080);

        // Multi-monitor layout where left monitor starts at x = -1920
        let r = local_rect_to_virtual_screen(RectI::new(100, 50, 500, 350), -1920, -100, bounds);
        assert_eq!(r, Some(RectI::new(-1820, -50, -1420, 250)));

        // Reversed coordinates normalize cleanly and clamp to bounds
        let rev = local_rect_to_virtual_screen(RectI::new(4000, 300, 100, 100), 0, 0, bounds);
        assert_eq!(rev, Some(RectI::new(100, 100, 3840, 300)));

        // Empty selection returns None
        assert_eq!(
            local_rect_to_virtual_screen(RectI::new(100, 100, 100, 200), 0, 0, bounds),
            None
        );
    }
}
