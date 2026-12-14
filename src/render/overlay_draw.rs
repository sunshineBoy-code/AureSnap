//! Overlay geometry layouts (resize handles, floating toolbar, magnifier loupe)
//! and hardware-accelerated Direct2D rendering of every overlay frame.

use std::collections::HashSet;
use std::mem::ManuallyDrop;

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D_POINT_2F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL;

use crate::annotation::{
    highlighter_width, AnnotationDoc, AnnotationItem, AnnotationKind, AnnotationTool,
    HIGHLIGHTER_ALPHA,
};
use crate::config::AppConfig;
use crate::render::d2d::{point_f_to_d2d, rect_f, rect_i_to_d2d, to_wide, D2DRenderer};
use crate::types::{CapturedImage, ColorRgba, PointF, PointI, RectI};

/// Visual size (width & height in pixels) of each selection resize handle.
pub const HANDLE_SIZE: i32 = 7;

/// Preset stroke widths cycled by the toolbar S / M / L button.
pub const STROKE_PRESETS: [f32; 3] = [2.0, 4.0, 7.0];

/// Magnifier grid cell count (15x15 pixels).
pub const MAG_CELLS: i32 = 15;
/// Magnifier zoom factor (8x nearest-neighbor blocks).
pub const MAG_SCALE: i32 = 8;
/// Magnifier pixel-grid size in pixels (120x120).
pub const MAG_GRID_SIZE: i32 = MAG_CELLS * MAG_SCALE;

/// One of the 8 resize handles around an active selection rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

/// Computes the 8 `HANDLE_SIZE x HANDLE_SIZE` handle rectangles centered on the
/// corners and edge midpoints of `sel.normalized()`.
pub fn handle_rects(sel: RectI) -> [(ResizeHandle, RectI); 8] {
    let r = sel.normalized();
    let half = HANDLE_SIZE / 2;
    let mx = (r.left + r.right) / 2;
    let my = (r.top + r.bottom) / 2;
    let at = |cx: i32, cy: i32| {
        RectI::new(
            cx - half,
            cy - half,
            cx - half + HANDLE_SIZE,
            cy - half + HANDLE_SIZE,
        )
    };
    [
        (ResizeHandle::TopLeft, at(r.left, r.top)),
        (ResizeHandle::Top, at(mx, r.top)),
        (ResizeHandle::TopRight, at(r.right, r.top)),
        (ResizeHandle::Right, at(r.right, my)),
        (ResizeHandle::BottomRight, at(r.right, r.bottom)),
        (ResizeHandle::Bottom, at(mx, r.bottom)),
        (ResizeHandle::BottomLeft, at(r.left, r.bottom)),
        (ResizeHandle::Left, at(r.left, my)),
    ]
}

/// Hit-tests `(x, y)` against the 8 resize handles of `sel`, expanding each
/// handle's hit box by `pad` pixels on every side.
pub fn hit_test_handle(sel: RectI, x: i32, y: i32, pad: i32) -> Option<ResizeHandle> {
    let p = pad.max(0);
    for (handle, rect) in handle_rects(sel) {
        let expanded = RectI::new(
            rect.left - p,
            rect.top - p,
            rect.right + p,
            rect.bottom + p,
        );
        if expanded.contains(x, y) {
            return Some(handle);
        }
    }
    None
}

/// Action triggered when clicking a button in the floating overlay toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    Tool(AnnotationTool),
    Color(usize),
    StrokeWidth,
    Undo,
    Redo,
    Ai,
    Ocr,
    Translate,
    ScrollCapture,
    Save,
    Pin,
    Copy,
    Close,
}

/// A single interactive button inside `ToolbarLayout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolbarButton {
    pub action: ToolbarAction,
    pub rect: RectI,
    pub label: &'static str,
}

/// Returns the localized Chinese hover tooltip label for a toolbar action using default hotkeys.
pub fn toolbar_tooltip_text(action: ToolbarAction) -> &'static str {
    match action {
        ToolbarAction::Tool(AnnotationTool::Rect) => "矩形",
        ToolbarAction::Tool(AnnotationTool::Ellipse) => "椭圆",
        ToolbarAction::Tool(AnnotationTool::Line) => "直线",
        ToolbarAction::Tool(AnnotationTool::Arrow) => "箭头",
        ToolbarAction::Tool(AnnotationTool::Brush) => "画笔",
        ToolbarAction::Tool(AnnotationTool::Highlighter) => "荧光笔",
        ToolbarAction::Tool(AnnotationTool::Mosaic) => "马赛克",
        ToolbarAction::Tool(AnnotationTool::Text) => "文字",
        ToolbarAction::Tool(AnnotationTool::StepNumber) => "序号",
        ToolbarAction::Tool(AnnotationTool::Select) => "选择",
        ToolbarAction::Color(_) => "颜色",
        ToolbarAction::StrokeWidth => "线宽",
        ToolbarAction::Undo => "撤销 (Ctrl+Z)",
        ToolbarAction::Redo => "重做 (Ctrl+Y)",
        ToolbarAction::Ai => "AI 表格、公式与截图问答",
        ToolbarAction::Ocr => "OCR 文字识别 (O)",
        ToolbarAction::Translate => "OCR 并翻译 (T)",
        ToolbarAction::ScrollCapture => "滚动长截图 (L)",
        ToolbarAction::Save => "保存 (Ctrl+S)",
        ToolbarAction::Pin => "贴图 (Ctrl+T)",
        ToolbarAction::Copy => "复制 (Ctrl+C)",
        ToolbarAction::Close => "取消 (Esc)",
    }
}

/// Returns the localized Chinese hover tooltip label for a toolbar action with
/// dynamically formatted user-configured hotkeys from `config`.
pub fn toolbar_tooltip_text_with_config(action: ToolbarAction, config: &AppConfig) -> String {
    match action {
        ToolbarAction::Undo => format!("撤销 ({})", config.undo_hotkey),
        ToolbarAction::Redo => format!("重做 ({})", config.redo_hotkey),
        ToolbarAction::Ocr => format!("OCR 文字识别 ({})", config.ocr_hotkey),
        ToolbarAction::Translate => format!("OCR 并翻译 ({})", config.translate_hotkey),
        ToolbarAction::ScrollCapture => format!("滚动长截图 ({})", config.overlay_scroll_hotkey),
        ToolbarAction::Save => format!("保存 ({})", config.overlay_save_hotkey),
        ToolbarAction::Pin => format!("贴图 ({})", config.overlay_pin_hotkey),
        ToolbarAction::Copy => format!("复制 ({})", config.overlay_copy_hotkey),
        _ => toolbar_tooltip_text(action).to_string(),
    }
}

/// Formats the magnifier loupe shortcut hint using the configured color-copy hotkey.
pub fn magnifier_hint_text(config: &AppConfig) -> String {
    format!("[{}] 复制色值  [Shift] 切换格式", config.copy_color_hotkey)
}

/// Computes the horizontally-centered top banner rectangle clamped to `screen_bounds`.
pub fn compute_banner_rect(banner_width: i32, banner_height: i32, screen_bounds: RectI) -> RectI {
    const TOP_MARGIN: i32 = 18;
    const EDGE_PAD: i32 = 8;

    let max_w = (screen_bounds.width() - EDGE_PAD * 2).max(1);
    let w = banner_width.clamp(1, max_w);
    let max_h = (screen_bounds.height() - EDGE_PAD * 2).max(1);
    let h = banner_height.clamp(1, max_h);

    let cx = (screen_bounds.left + screen_bounds.right) / 2;
    let max_left = (screen_bounds.right - w - EDGE_PAD).max(screen_bounds.left);
    let min_left = (screen_bounds.left + EDGE_PAD).min(max_left);
    let left = (cx - w / 2).clamp(min_left, max_left);

    let max_top = (screen_bounds.bottom - h - EDGE_PAD).max(screen_bounds.top);
    let top = (screen_bounds.top + TOP_MARGIN).clamp(screen_bounds.top + EDGE_PAD, max_top);

    RectI::from_xywh(left, top, w, h)
}

/// Computes the screen-clamped rectangle for a toolbar hover tooltip pill,
/// preferring placement above the toolbar and flipping below when near the top edge.
pub fn compute_tooltip_rect(
    button_rect: RectI,
    toolbar_bounds: RectI,
    pill_width: i32,
    pill_height: i32,
    screen_bounds: RectI,
) -> RectI {
    const GAP: i32 = 6;
    const EDGE_PAD: i32 = 4;

    let btn_cx = (button_rect.left + button_rect.right) / 2;
    let max_left = (screen_bounds.right - pill_width - EDGE_PAD).max(screen_bounds.left);
    let min_left = (screen_bounds.left + EDGE_PAD).min(max_left);
    let left = (btn_cx - pill_width / 2).clamp(min_left, max_left);

    let above_top = toolbar_bounds.top - GAP - pill_height;
    let below_top = toolbar_bounds.bottom + GAP;
    let top = if above_top >= screen_bounds.top + EDGE_PAD {
        above_top
    } else if below_top + pill_height <= screen_bounds.bottom - EDGE_PAD {
        below_top
    } else {
        let max_top = (screen_bounds.bottom - pill_height - EDGE_PAD).max(screen_bounds.top);
        above_top.clamp(screen_bounds.top + EDGE_PAD, max_top)
    };

    RectI::from_xywh(left, top, pill_width, pill_height)
}

/// Pure geometric layout of the floating overlay toolbar.
#[derive(Debug, Clone)]
pub struct ToolbarLayout {
    pub bounds: RectI,
    pub buttons: Vec<ToolbarButton>,
    pub separators: Vec<i32>,
}

impl ToolbarLayout {
    /// Computes the toolbar bounds and button rects relative to `selection`
    /// and clamped to `screen_bounds`.
    pub fn compute(selection: RectI, screen_bounds: RectI) -> Self {
        const PAD_X: i32 = 8;
        const PAD_Y: i32 = 5;
        const BTN_SIZE: i32 = 28;
        const BTN_GAP: i32 = 2;
        const SWATCH_SIZE: i32 = 18;
        const SWATCH_GAP: i32 = 4;
        const SEP_GAP: i32 = 11;
        const BAR_HEIGHT: i32 = BTN_SIZE + PAD_Y * 2;
        const MARGIN: i32 = 8;
        const EDGE_PAD: i32 = 4;

        let tool_defs: [(AnnotationTool, &'static str); 9] = [
            (AnnotationTool::Rect, "矩形"),
            (AnnotationTool::Ellipse, "椭圆"),
            (AnnotationTool::Line, "直线"),
            (AnnotationTool::Arrow, "箭头"),
            (AnnotationTool::Brush, "画笔"),
            (AnnotationTool::Highlighter, "荧光笔"),
            (AnnotationTool::Mosaic, "马赛克"),
            (AnnotationTool::Text, "文字"),
            (AnnotationTool::StepNumber, "序号"),
        ];

        // First compute total width in local bar coordinates.
        let mut cursor_x = PAD_X;
        let mut local_buttons: Vec<(ToolbarAction, i32, i32, i32, i32, &'static str)> =
            Vec::with_capacity(28);
        let mut local_seps: Vec<i32> = Vec::with_capacity(5);

        // Group 1: annotation tools
        for (i, (tool, label)) in tool_defs.iter().enumerate() {
            if i > 0 {
                cursor_x += BTN_GAP;
            }
            local_buttons.push((
                ToolbarAction::Tool(*tool),
                cursor_x,
                PAD_Y,
                BTN_SIZE,
                BTN_SIZE,
                label,
            ));
            cursor_x += BTN_SIZE;
        }

        // Separator 1
        local_seps.push(cursor_x + SEP_GAP / 2);
        cursor_x += SEP_GAP;

        // Group 2: 8 color swatches + stroke width toggle
        let swatch_y = (BAR_HEIGHT - SWATCH_SIZE) / 2;
        for i in 0..ColorRgba::PALETTE.len() {
            if i > 0 {
                cursor_x += SWATCH_GAP;
            }
            local_buttons.push((
                ToolbarAction::Color(i),
                cursor_x,
                swatch_y,
                SWATCH_SIZE,
                SWATCH_SIZE,
                "颜色",
            ));
            cursor_x += SWATCH_SIZE;
        }
        cursor_x += 6;
        local_buttons.push((
            ToolbarAction::StrokeWidth,
            cursor_x,
            PAD_Y,
            BTN_SIZE,
            BTN_SIZE,
            "线宽",
        ));
        cursor_x += BTN_SIZE;

        // Separator 2
        local_seps.push(cursor_x + SEP_GAP / 2);
        cursor_x += SEP_GAP;

        // Group 3: Undo / Redo
        local_buttons.push((
            ToolbarAction::Undo,
            cursor_x,
            PAD_Y,
            BTN_SIZE,
            BTN_SIZE,
            "撤销 (Ctrl+Z)",
        ));
        cursor_x += BTN_SIZE + BTN_GAP;
        local_buttons.push((
            ToolbarAction::Redo,
            cursor_x,
            PAD_Y,
            BTN_SIZE,
            BTN_SIZE,
            "重做 (Ctrl+Y)",
        ));
        cursor_x += BTN_SIZE;

        // Separator 3
        local_seps.push(cursor_x + SEP_GAP / 2);
        cursor_x += SEP_GAP;

        // Group 4: OCR, Translate, AI, Scroll Capture
        let smart_defs = [
            (ToolbarAction::Ocr, "OCR 文字识别 (O)"),
            (ToolbarAction::Translate, "OCR 并翻译 (T)"),
            (ToolbarAction::Ai, "AI 表格、公式与截图问答"),
            (ToolbarAction::ScrollCapture, "滚动长截图 (L)"),
        ];
        for (i, (act, label)) in smart_defs.iter().enumerate() {
            if i > 0 {
                cursor_x += BTN_GAP;
            }
            local_buttons.push((*act, cursor_x, PAD_Y, BTN_SIZE, BTN_SIZE, label));
            cursor_x += BTN_SIZE;
        }

        // Separator 4
        local_seps.push(cursor_x + SEP_GAP / 2);
        cursor_x += SEP_GAP;

        // Group 5: Save, Pin, Copy, Close
        let action_defs = [
            (ToolbarAction::Save, "保存 (Ctrl+S)"),
            (ToolbarAction::Pin, "贴图 (Ctrl+T)"),
            (ToolbarAction::Copy, "复制 (Enter)"),
            (ToolbarAction::Close, "取消 (Esc)"),
        ];
        for (i, (act, label)) in action_defs.iter().enumerate() {
            if i > 0 {
                cursor_x += BTN_GAP;
            }
            local_buttons.push((*act, cursor_x, PAD_Y, BTN_SIZE, BTN_SIZE, label));
            cursor_x += BTN_SIZE;
        }

        let bar_width = cursor_x + PAD_X;
        let sel = selection.normalized();

        // Smart vertical positioning: below -> above -> inside bottom.
        let below_top = sel.bottom + MARGIN;
        let above_top = sel.top - MARGIN - BAR_HEIGHT;
        let bar_top = if below_top + BAR_HEIGHT <= screen_bounds.bottom - EDGE_PAD {
            below_top
        } else if above_top >= screen_bounds.top + EDGE_PAD {
            above_top
        } else {
            let max_top = (screen_bounds.bottom - BAR_HEIGHT - EDGE_PAD).max(screen_bounds.top);
            (sel.bottom - BAR_HEIGHT - MARGIN).clamp(screen_bounds.top + EDGE_PAD, max_top)
        };

        // Right-align to selection right edge, clamped to screen bounds.
        let max_left = (screen_bounds.right - bar_width - EDGE_PAD).max(screen_bounds.left);
        let min_left = (screen_bounds.left + EDGE_PAD).min(max_left);
        let bar_left = (sel.right - bar_width).clamp(min_left, max_left);

        let bounds = RectI::from_xywh(bar_left, bar_top, bar_width, BAR_HEIGHT);
        let buttons = local_buttons
            .into_iter()
            .map(|(action, lx, ly, w, h, label)| ToolbarButton {
                action,
                rect: RectI::from_xywh(bar_left + lx, bar_top + ly, w, h),
                label,
            })
            .collect();
        let separators = local_seps.into_iter().map(|sx| bar_left + sx).collect();

        Self {
            bounds,
            buttons,
            separators,
        }
    }

    /// Returns the `ToolbarAction` whose button contains `(x, y)`, if any.
    pub fn hit_test(&self, x: i32, y: i32) -> Option<ToolbarAction> {
        if !self.bounds.contains(x, y) {
            return None;
        }
        for btn in &self.buttons {
            if btn.rect.contains(x, y) {
                return Some(btn.action);
            }
        }
        None
    }

    /// Returns `true` if `(x, y)` lies anywhere inside the toolbar rectangle.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.bounds.contains(x, y)
    }
}

/// Pure geometric layout for the magnifier loupe HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MagnifierLayout {
    pub bounds: RectI,
    pub grid_rect: RectI,
    pub info_rect: RectI,
}

impl MagnifierLayout {
    /// Computes the magnifier loupe rectangle near `cursor`, auto-flipping away
    /// from screen edges so it never clips off-screen.
    pub fn compute(cursor: PointI, screen_bounds: RectI) -> Self {
        const BOX_W: i32 = 172;
        const PAD_TOP: i32 = 6;
        const INFO_H: i32 = 54;
        const BOX_H: i32 = PAD_TOP + MAG_GRID_SIZE + INFO_H;
        const OFFSET: i32 = 20;
        const EDGE_PAD: i32 = 8;

        let mut left = cursor.x + OFFSET;
        if left + BOX_W > screen_bounds.right - EDGE_PAD {
            left = cursor.x - OFFSET - BOX_W;
        }
        let max_left = (screen_bounds.right - BOX_W - EDGE_PAD).max(screen_bounds.left);
        let min_left = (screen_bounds.left + EDGE_PAD).min(max_left);
        left = left.clamp(min_left, max_left);

        let mut top = cursor.y + OFFSET;
        if top + BOX_H > screen_bounds.bottom - EDGE_PAD {
            top = cursor.y - OFFSET - BOX_H;
        }
        let max_top = (screen_bounds.bottom - BOX_H - EDGE_PAD).max(screen_bounds.top);
        let min_top = (screen_bounds.top + EDGE_PAD).min(max_top);
        top = top.clamp(min_top, max_top);

        let grid_left = left + (BOX_W - MAG_GRID_SIZE) / 2;
        let grid_top = top + PAD_TOP;

        Self {
            bounds: RectI::from_xywh(left, top, BOX_W, BOX_H),
            grid_rect: RectI::from_xywh(grid_left, grid_top, MAG_GRID_SIZE, MAG_GRID_SIZE),
            info_rect: RectI::from_xywh(left, grid_top + MAG_GRID_SIZE, BOX_W, INFO_H),
        }
    }
}

/// All read-only state required to render a single overlay frame.
pub struct OverlayRenderState<'a> {
    pub screen: &'a CapturedImage,
    pub bg_bitmap: &'a ID2D1Bitmap,
    pub config: &'a AppConfig,
    pub hover_rect: Option<RectI>,
    pub selection: Option<RectI>,
    pub cursor: PointI,
    pub show_magnifier: bool,
    pub show_hex: bool,
    pub show_toolbar: bool,
    pub toolbar: Option<&'a ToolbarLayout>,
    pub hovered_button: Option<ToolbarAction>,
    pub active_tool: AnnotationTool,
    pub active_color: ColorRgba,
    pub active_stroke_width: f32,
    pub doc: &'a AnnotationDoc,
    pub editing_text: bool,
    pub caret_visible: bool,
    pub top_banner: Option<&'a str>,
}

/// Renders one complete frame of the capture overlay using Direct2D.
pub fn render_overlay(
    renderer: &mut D2DRenderer,
    state: &OverlayRenderState<'_>,
) -> Result<(), String> {
    let w = state.screen.width as f32;
    let h = state.screen.height as f32;
    let screen_bounds = RectI::new(0, 0, state.screen.width as i32, state.screen.height as i32);

    unsafe {
        renderer.rt.BeginDraw();

        // 1. Full captured desktop background bitmap.
        let full_rect = rect_f(0.0, 0.0, w, h);
        renderer.rt.DrawBitmap(
            state.bg_bitmap,
            Some(&full_rect),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            Some(&full_rect),
        );

        // 2 & 3. Dimmed mask, hover highlight or selection + annotations + handles + size pill.
        if let Some(raw_sel) = state.selection {
            let sel = raw_sel.normalized().clamp_to(&screen_bounds);
            if !sel.is_empty() {
                draw_dim_mask_outside(renderer, sel, w, h);

                // 4. Clipped committed & active annotations inside selection.
                let clip_rect = rect_i_to_d2d(sel);
                renderer
                    .rt
                    .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                for item in state.doc.items() {
                    draw_annotation(renderer, state.screen, item, false, false);
                }
                if let Some(active) = state.doc.active() {
                    draw_annotation(
                        renderer,
                        state.screen,
                        active,
                        state.editing_text,
                        state.caret_visible,
                    );
                }

                renderer.rt.PopAxisAlignedClip();

                // Crisp 1px bright blue selection border aligned to pixel centers.
                renderer.set_brush_color(ColorRgba::rgb(0x00, 0xA8, 0xFF));
                let border_rect = rect_f(
                    sel.left as f32 + 0.5,
                    sel.top as f32 + 0.5,
                    sel.right as f32 - 0.5,
                    sel.bottom as f32 - 0.5,
                );
                renderer
                    .rt
                    .DrawRectangle(&border_rect, &renderer.brush, 1.0, None);

                // 8 white/blue 7x7 resize handles.
                for (_, hrect) in handle_rects(sel) {
                    let hr = rect_i_to_d2d(hrect);
                    renderer.set_brush_color(ColorRgba::WHITE);
                    renderer.rt.FillRectangle(&hr, &renderer.brush);
                    renderer.set_brush_color(ColorRgba::rgb(0x00, 0x7A, 0xFF));
                    let stroke_r = rect_f(
                        hr.left + 0.5,
                        hr.top + 0.5,
                        hr.right - 0.5,
                        hr.bottom - 0.5,
                    );
                    renderer
                        .rt
                        .DrawRectangle(&stroke_r, &renderer.brush, 1.0, None);
                }

                // Top-left dimension pill.
                draw_dimension_pill(renderer, sel, screen_bounds);
            } else {
                draw_full_dim_mask(renderer, w, h);
            }
        } else if let Some(raw_hr) = state.hover_rect {
            let hr = raw_hr.normalized().clamp_to(&screen_bounds);
            if !hr.is_empty() {
                draw_dim_mask_outside(renderer, hr, w, h);

                // Crisp 2px sky-blue highlight border around hover-detected window.
                renderer.set_brush_color(ColorRgba::rgb(0x00, 0xB4, 0xFF));
                let border_rect = rect_f(
                    hr.left as f32 + 1.0,
                    hr.top as f32 + 1.0,
                    hr.right as f32 - 1.0,
                    hr.bottom as f32 - 1.0,
                );
                renderer
                    .rt
                    .DrawRectangle(&border_rect, &renderer.brush, 2.0, None);

                draw_dimension_pill(renderer, hr, screen_bounds);
            } else {
                draw_full_dim_mask(renderer, w, h);
            }
        } else {
            draw_full_dim_mask(renderer, w, h);
        }

        // 5. Floating dark translucent toolbar.
        if state.show_toolbar {
            if let Some(toolbar) = state.toolbar {
                draw_toolbar(renderer, toolbar, state, screen_bounds);
            }
        }

        // 6. Magnifier loupe HUD.
        if state.show_magnifier {
            draw_magnifier(renderer, state, screen_bounds);
        }

        // 7. Optional top banner hint (e.g., scroll capture region selection prompt).
        if let Some(banner_text) = state.top_banner {
            draw_top_banner(renderer, banner_text, screen_bounds);
        }

        renderer
            .rt
            .EndDraw(None, None)
            .map_err(|e| format!("Direct2D EndDraw failed: {e}"))
    }
}

unsafe fn draw_full_dim_mask(renderer: &D2DRenderer, w: f32, h: f32) {
    renderer.set_brush_rgba(0.0, 0.0, 0.0, 0.45);
    renderer
        .rt
        .FillRectangle(&rect_f(0.0, 0.0, w, h), &renderer.brush);
}

unsafe fn draw_dim_mask_outside(renderer: &D2DRenderer, sel: RectI, w: f32, h: f32) {
    renderer.set_brush_rgba(0.0, 0.0, 0.0, 0.45);
    let l = sel.left as f32;
    let t = sel.top as f32;
    let r = sel.right as f32;
    let b = sel.bottom as f32;

    if t > 0.0 {
        renderer
            .rt
            .FillRectangle(&rect_f(0.0, 0.0, w, t), &renderer.brush);
    }
    if b < h {
        renderer
            .rt
            .FillRectangle(&rect_f(0.0, b, w, h), &renderer.brush);
    }
    if l > 0.0 && b > t {
        renderer
            .rt
            .FillRectangle(&rect_f(0.0, t, l, b), &renderer.brush);
    }
    if r < w && b > t {
        renderer
            .rt
            .FillRectangle(&rect_f(r, t, w, b), &renderer.brush);
    }
}

unsafe fn draw_dimension_pill(renderer: &D2DRenderer, sel: RectI, screen_bounds: RectI) {
    let label = format!("{} × {}", sel.width(), sel.height());
    let (tw, _th) = renderer.measure_text(&label, &renderer.ui_text_format, 300.0, 24.0);
    let pill_w = (tw.ceil() + 14.0).max(58.0);
    let pill_h = 22.0f32;

    let mut x = sel.left as f32;
    let mut y = sel.top as f32 - pill_h - 6.0;
    if y < screen_bounds.top as f32 + 4.0 {
        y = sel.top as f32 + 6.0;
        x = (sel.left as f32 + 6.0).min(screen_bounds.right as f32 - pill_w - 4.0);
    }
    x = x.clamp(
        screen_bounds.left as f32 + 4.0,
        (screen_bounds.right as f32 - pill_w - 4.0).max(screen_bounds.left as f32),
    );

    let bg = D2D1_ROUNDED_RECT {
        rect: rect_f(x, y, x + pill_w, y + pill_h),
        radiusX: 4.0,
        radiusY: 4.0,
    };
    renderer.set_brush_rgba(0.09, 0.09, 0.11, 0.86);
    renderer.rt.FillRoundedRectangle(&bg, &renderer.brush);

    renderer.set_brush_color(ColorRgba::WHITE);
    let wide = to_wide(&label);
    renderer.rt.DrawText(
        &wide,
        &renderer.ui_text_center,
        &bg.rect,
        &renderer.brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

unsafe fn draw_annotation(
    renderer: &mut D2DRenderer,
    screen: &CapturedImage,
    item: &AnnotationItem,
    is_editing_text: bool,
    caret_visible: bool,
) {
    let sw = item.stroke_width.max(1.0);
    match &item.kind {
        AnnotationKind::Rect { start, end } => {
            let r = rect_f(
                start.x.min(end.x),
                start.y.min(end.y),
                start.x.max(end.x),
                start.y.max(end.y),
            );
            renderer.set_brush_color(item.color);
            renderer.rt.DrawRectangle(&r, &renderer.brush, sw, None);
        }
        AnnotationKind::Ellipse { start, end } => {
            let cx = (start.x + end.x) * 0.5;
            let cy = (start.y + end.y) * 0.5;
            let rx = ((end.x - start.x) * 0.5).abs();
            let ry = ((end.y - start.y) * 0.5).abs();
            let ellipse = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: rx,
                radiusY: ry,
            };
            renderer.set_brush_color(item.color);
            renderer
                .rt
                .DrawEllipse(&ellipse, &renderer.brush, sw, None);
        }
        AnnotationKind::Line { start, end } => {
            renderer.set_brush_color(item.color);
            renderer.rt.DrawLine(
                point_f_to_d2d(*start),
                point_f_to_d2d(*end),
                &renderer.brush,
                sw,
                &renderer.round_stroke,
            );
        }
        AnnotationKind::Arrow { start, end } => {
            draw_arrow(renderer, *start, *end, item.color, sw);
        }
        AnnotationKind::Brush { points } => {
            renderer.set_brush_color(item.color);
            if points.len() == 1 {
                let ellipse = D2D1_ELLIPSE {
                    point: point_f_to_d2d(points[0]),
                    radiusX: sw * 0.5,
                    radiusY: sw * 0.5,
                };
                renderer.rt.FillEllipse(&ellipse, &renderer.brush);
            } else {
                for seg in points.windows(2) {
                    renderer.rt.DrawLine(
                        point_f_to_d2d(seg[0]),
                        point_f_to_d2d(seg[1]),
                        &renderer.brush,
                        sw,
                        &renderer.round_stroke,
                    );
                }
            }
        }
        AnnotationKind::Highlighter { points } => {
            draw_highlighter(renderer, points, item.color, sw);
        }
        AnnotationKind::Mosaic { points, block_size } => {
            let bs = (*block_size).max(2) as i32;
            let radius = (sw * 2.5).max(bs as f32);
            let mut visited: HashSet<(i32, i32)> = HashSet::new();
            let img_w = screen.width as i32;
            let img_h = screen.height as i32;

            for pt in points {
                let min_bx = ((pt.x - radius).floor() as i32).div_euclid(bs);
                let max_bx = ((pt.x + radius).ceil() as i32).div_euclid(bs);
                let min_by = ((pt.y - radius).floor() as i32).div_euclid(bs);
                let max_by = ((pt.y + radius).ceil() as i32).div_euclid(bs);

                for by in min_by..=max_by {
                    for bx in min_bx..=max_bx {
                        let cx = bx * bs + bs / 2;
                        let cy = by * bs + bs / 2;
                        let dx = cx as f32 - pt.x;
                        let dy = cy as f32 - pt.y;
                        if dx * dx + dy * dy <= radius * radius && visited.insert((bx, by)) {
                            let sx = cx.clamp(0, img_w.saturating_sub(1));
                            let sy = cy.clamp(0, img_h.saturating_sub(1));
                            if let Some(c) = screen.sample_pixel(sx, sy) {
                                renderer.set_brush_color(ColorRgba::rgb(c.r, c.g, c.b));
                                let x0 = (bx * bs) as f32;
                                let y0 = (by * bs) as f32;
                                renderer.rt.FillRectangle(
                                    &rect_f(x0, y0, x0 + bs as f32, y0 + bs as f32),
                                    &renderer.brush,
                                );
                            }
                        }
                    }
                }
            }
        }
        AnnotationKind::StepNumber {
            pos,
            number,
            radius,
        } => {
            let r = radius.max(8.0);
            let ellipse = D2D1_ELLIPSE {
                point: point_f_to_d2d(*pos),
                radiusX: r,
                radiusY: r,
            };
            renderer.set_brush_color(item.color);
            renderer.rt.FillEllipse(&ellipse, &renderer.brush);
            renderer.set_brush_color(ColorRgba::WHITE);
            renderer
                .rt
                .DrawEllipse(&ellipse, &renderer.brush, 1.5, None);

            let label = number.to_string();
            let wide = to_wide(&label);
            let text_rect = rect_f(pos.x - r, pos.y - r, pos.x + r, pos.y + r);
            renderer.rt.DrawText(
                &wide,
                &renderer.ui_text_bold_center,
                &text_rect,
                &renderer.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        AnnotationKind::Text {
            pos,
            text,
            font_size,
        } => {
            if let Ok(fmt) = renderer.annotation_text_format(*font_size) {
                let (tw, th) = if text.is_empty() {
                    (0.0, font_size * 1.35)
                } else {
                    renderer.measure_text(text, &fmt, 2000.0, 2000.0)
                };

                if is_editing_text {
                    let box_w = tw.max(24.0) + 10.0;
                    let box_h = th.max(font_size * 1.35) + 6.0;
                    let box_rect = rect_f(pos.x - 4.0, pos.y - 3.0, pos.x - 4.0 + box_w, pos.y - 3.0 + box_h);
                    renderer.set_brush_rgba(0.0, 0.0, 0.0, 0.25);
                    renderer.rt.FillRectangle(&box_rect, &renderer.brush);
                    renderer.set_brush_rgba(0.0, 0.66, 1.0, 0.85);
                    renderer
                        .rt
                        .DrawRectangle(&box_rect, &renderer.brush, 1.0, None);
                }

                if !text.is_empty() {
                    let wide = to_wide(text);
                    let layout_rect = rect_f(pos.x, pos.y, pos.x + 2000.0, pos.y + 2000.0);
                    renderer.set_brush_color(item.color);
                    renderer.rt.DrawText(
                        &wide,
                        &fmt,
                        &layout_rect,
                        &renderer.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }

                if is_editing_text && caret_visible {
                    let caret_x = pos.x + tw + 1.0;
                    let caret_h = th.max(font_size * 1.2);
                    renderer.set_brush_color(item.color);
                    renderer.rt.DrawLine(
                        D2D_POINT_2F {
                            x: caret_x,
                            y: pos.y + 1.0,
                        },
                        D2D_POINT_2F {
                            x: caret_x,
                            y: pos.y + caret_h,
                        },
                        &renderer.brush,
                        1.5,
                        None,
                    );
                }
            }
        }
    }
}

unsafe fn draw_arrow(
    renderer: &D2DRenderer,
    start: PointF,
    end: PointF,
    color: ColorRgba,
    stroke_width: f32,
) {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }

    let ux = dx / len;
    let uy = dy / len;
    let head_len = (stroke_width * 4.2).clamp(11.0, 32.0).min(len * 0.85);
    let head_half_w = head_len * 0.48;

    let base_x = end.x - ux * head_len;
    let base_y = end.y - uy * head_len;

    // Shaft stops slightly inside arrowhead base so there is no gap.
    let shaft_end = D2D_POINT_2F {
        x: end.x - ux * (head_len * 0.7),
        y: end.y - uy * (head_len * 0.7),
    };

    renderer.set_brush_color(color);
    renderer.rt.DrawLine(
        point_f_to_d2d(start),
        shaft_end,
        &renderer.brush,
        stroke_width,
        &renderer.round_stroke,
    );

    let left_pt = D2D_POINT_2F {
        x: base_x - uy * head_half_w,
        y: base_y + ux * head_half_w,
    };
    let right_pt = D2D_POINT_2F {
        x: base_x + uy * head_half_w,
        y: base_y - ux * head_half_w,
    };

    if let Ok(geo) = renderer.factory.CreatePathGeometry() {
        if let Ok(sink) = geo.Open() {
            sink.BeginFigure(point_f_to_d2d(end), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(left_pt);
            sink.AddLine(right_pt);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            renderer.rt.FillGeometry(&geo, &renderer.brush, None);
        }
    }
}

unsafe fn draw_highlighter(
    renderer: &D2DRenderer,
    points: &[PointF],
    color: ColorRgba,
    stroke_width: f32,
) {
    if points.is_empty() {
        return;
    }

    let hl_w = highlighter_width(stroke_width);
    let pad = hl_w * 0.5 + 2.0;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in points {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }

    let opacity = (color.a as f32 / 255.0) * HIGHLIGHTER_ALPHA;
    let path_geo = if points.len() >= 2 {
        renderer.factory.CreatePathGeometry().ok().and_then(|geo| {
            let sink = geo.Open().ok()?;
            sink.BeginFigure(point_f_to_d2d(points[0]), D2D1_FIGURE_BEGIN_HOLLOW);
            for pt in &points[1..] {
                sink.AddLine(point_f_to_d2d(*pt));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(geo)
        })
    } else {
        None
    };

    if let Some(layer) = &renderer.layer {
        let params = D2D1_LAYER_PARAMETERS {
            contentBounds: rect_f(min_x - pad, min_y - pad, max_x + pad, max_y + pad),
            geometricMask: ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        renderer.rt.PushLayer(&params, layer);
        renderer.set_brush_color(ColorRgba::rgb(color.r, color.g, color.b));
        if let Some(geo) = &path_geo {
            renderer
                .rt
                .DrawGeometry(geo, &renderer.brush, hl_w, &renderer.round_stroke);
        } else {
            let ellipse = D2D1_ELLIPSE {
                point: point_f_to_d2d(points[0]),
                radiusX: hl_w * 0.5,
                radiusY: hl_w * 0.5,
            };
            renderer.rt.FillEllipse(&ellipse, &renderer.brush);
        }
        renderer.rt.PopLayer();
    } else {
        let alpha_u8 = (opacity * 255.0).round().clamp(1.0, 255.0) as u8;
        renderer.set_brush_color(ColorRgba::new(color.r, color.g, color.b, alpha_u8));
        if let Some(geo) = &path_geo {
            renderer
                .rt
                .DrawGeometry(geo, &renderer.brush, hl_w, &renderer.round_stroke);
        } else {
            let ellipse = D2D1_ELLIPSE {
                point: point_f_to_d2d(points[0]),
                radiusX: hl_w * 0.5,
                radiusY: hl_w * 0.5,
            };
            renderer.rt.FillEllipse(&ellipse, &renderer.brush);
        }
    }
}

unsafe fn draw_toolbar(
    renderer: &D2DRenderer,
    toolbar: &ToolbarLayout,
    state: &OverlayRenderState<'_>,
    screen_bounds: RectI,
) {
    use crate::ui::theme;
    let tint = |value, alpha| {
        let v = theme::rgb(value);
        renderer.set_brush_color(ColorRgba::new(
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
            alpha,
        ));
    };
    let bar_rr = D2D1_ROUNDED_RECT {
        rect: rect_i_to_d2d(toolbar.bounds),
        radiusX: 7.0,
        radiusY: 7.0,
    };
    tint(theme::SURFACE, 248);
    renderer.rt.FillRoundedRectangle(&bar_rr, &renderer.brush);
    tint(theme::LINE, 255);
    renderer
        .rt
        .DrawRoundedRectangle(&bar_rr, &renderer.brush, 1.0, None);

    // Subtle vertical separators between button groups.
    tint(theme::LINE, 255);
    let sep_top = toolbar.bounds.top as f32 + 8.0;
    let sep_bottom = toolbar.bounds.bottom as f32 - 8.0;
    for &sx in &toolbar.separators {
        let x = sx as f32 + 0.5;
        renderer.rt.DrawLine(
            D2D_POINT_2F { x, y: sep_top },
            D2D_POINT_2F { x, y: sep_bottom },
            &renderer.brush,
            1.0,
            None,
        );
    }

    for btn in &toolbar.buttons {
        let is_hovered = state.hovered_button == Some(btn.action);
        let is_active = match btn.action {
            ToolbarAction::Tool(t) => state.active_tool == t,
            ToolbarAction::Color(idx) => {
                ColorRgba::PALETTE.get(idx).copied() == Some(state.active_color)
            }
            _ => false,
        };

        let r = rect_i_to_d2d(btn.rect);
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;

        match btn.action {
            ToolbarAction::Color(idx) => {
                let swatch = ColorRgba::PALETTE[idx];
                let rad = 6.5f32;
                let ell = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: rad,
                    radiusY: rad,
                };
                renderer.set_brush_color(swatch);
                renderer.rt.FillEllipse(&ell, &renderer.brush);
                if is_active {
                    let ring = D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: rad + 2.0,
                        radiusY: rad + 2.0,
                    };
                    tint(theme::INK, 255);
                    renderer.rt.DrawEllipse(&ring, &renderer.brush, 1.5, None);
                } else if is_hovered || swatch == ColorRgba::BLACK || swatch == ColorRgba::WHITE {
                    tint(theme::INK, if is_hovered { 204 } else { 90 });
                    renderer.rt.DrawEllipse(&ell, &renderer.brush, 1.0, None);
                }
            }
            _ => {
                // Button background highlight for active / hover.
                if is_active {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    tint(theme::ACCENT, 255);
                    renderer.rt.FillRoundedRectangle(&rr, &renderer.brush);
                } else if is_hovered {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    if btn.action == ToolbarAction::Close {
                        renderer.set_brush_rgba(0.92, 0.24, 0.22, 0.85);
                    } else if btn.action == ToolbarAction::Copy {
                        renderer.set_brush_rgba(0.05, 0.49, 0.30, 1.0);
                    } else {
                        tint(theme::LINE, 255);
                    }
                    renderer.rt.FillRoundedRectangle(&rr, &renderer.brush);
                }

                // Icon foreground color.
                let enabled = match btn.action {
                    ToolbarAction::Undo => state.doc.can_undo(),
                    ToolbarAction::Redo => state.doc.can_redo(),
                    _ => true,
                };
                if is_active
                    || (is_hovered
                        && matches!(btn.action, ToolbarAction::Close | ToolbarAction::Copy))
                {
                    renderer.set_brush_color(ColorRgba::WHITE);
                } else if enabled {
                    tint(theme::INK, 255);
                } else {
                    tint(theme::MUTED, 130);
                }

                draw_toolbar_icon(renderer, btn.action, r, cx, cy, state.active_stroke_width);
            }
        }
    }

    // Hover tooltip pill above (or below) the hovered toolbar button.
    if let Some(hovered_action) = state.hovered_button {
        if let Some(btn) = toolbar.buttons.iter().find(|b| b.action == hovered_action) {
            draw_toolbar_tooltip(renderer, btn, toolbar.bounds, screen_bounds, state.config);
        }
    }
}

unsafe fn draw_toolbar_tooltip(
    renderer: &D2DRenderer,
    btn: &ToolbarButton,
    toolbar_bounds: RectI,
    screen_bounds: RectI,
    config: &AppConfig,
) {
    let label = toolbar_tooltip_text_with_config(btn.action, config);
    let (tw, _th) = renderer.measure_text(&label, &renderer.ui_tooltip_format, 240.0, 24.0);
    let pill_w = (tw.ceil() as i32 + 16).max(38);
    let pill_h = 22i32;
    let pill_rect = compute_tooltip_rect(btn.rect, toolbar_bounds, pill_w, pill_h, screen_bounds);

    let rr = D2D1_ROUNDED_RECT {
        rect: rect_i_to_d2d(pill_rect),
        radiusX: 4.5,
        radiusY: 4.5,
    };
    renderer.set_brush_rgba(0.08, 0.08, 0.10, 0.94);
    renderer.rt.FillRoundedRectangle(&rr, &renderer.brush);
    renderer.set_brush_rgba(1.0, 1.0, 1.0, 0.18);
    renderer
        .rt
        .DrawRoundedRectangle(&rr, &renderer.brush, 1.0, None);

    let wide = to_wide(&label);
    renderer.set_brush_rgba(0.97, 0.98, 1.0, 1.0);
    renderer.rt.DrawText(
        &wide,
        &renderer.ui_tooltip_format,
        &rr.rect,
        &renderer.brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

unsafe fn draw_toolbar_icon(
    renderer: &D2DRenderer,
    action: ToolbarAction,
    r: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
    cx: f32,
    cy: f32,
    active_stroke: f32,
) {
    match action {
        ToolbarAction::Tool(AnnotationTool::Rect) => {
            renderer.rt.DrawRectangle(
                &rect_f(cx - 7.0, cy - 5.5, cx + 7.0, cy + 5.5),
                &renderer.brush,
                1.6,
                None,
            );
        }
        ToolbarAction::Tool(AnnotationTool::Ellipse) => {
            let ell = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: 7.0,
                radiusY: 5.5,
            };
            renderer.rt.DrawEllipse(&ell, &renderer.brush, 1.6, None);
        }
        ToolbarAction::Tool(AnnotationTool::Line) => {
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 6.5,
                    y: cy + 5.5,
                },
                D2D_POINT_2F {
                    x: cx + 6.5,
                    y: cy - 5.5,
                },
                &renderer.brush,
                1.8,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Tool(AnnotationTool::Arrow) => {
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 6.5,
                    y: cy + 5.5,
                },
                D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy - 5.0,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy - 5.0,
                },
                D2D_POINT_2F {
                    x: cx + 0.5,
                    y: cy - 5.0,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy - 5.0,
                },
                D2D_POINT_2F {
                    x: cx + 5.5,
                    y: cy + 0.5,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Tool(AnnotationTool::Brush) => {
            let pts = [
                D2D_POINT_2F {
                    x: cx - 7.0,
                    y: cy + 3.0,
                },
                D2D_POINT_2F {
                    x: cx - 2.5,
                    y: cy - 4.0,
                },
                D2D_POINT_2F {
                    x: cx + 2.5,
                    y: cy + 4.0,
                },
                D2D_POINT_2F {
                    x: cx + 7.0,
                    y: cy - 3.0,
                },
            ];
            for seg in pts.windows(2) {
                renderer.rt.DrawLine(
                    seg[0],
                    seg[1],
                    &renderer.brush,
                    1.7,
                    &renderer.round_stroke,
                );
            }
        }
        ToolbarAction::Tool(AnnotationTool::Highlighter) => {
            // Crisp tilted chisel-tip highlighter marker + bottom highlight bar.
            if let Ok(body) = renderer.factory.CreatePathGeometry() {
                if let Ok(sink) = body.Open() {
                    sink.BeginFigure(
                        D2D_POINT_2F {
                            x: cx + 1.5,
                            y: cy - 6.5,
                        },
                        D2D1_FIGURE_BEGIN_HOLLOW,
                    );
                    sink.AddLine(D2D_POINT_2F {
                        x: cx + 6.0,
                        y: cy - 2.0,
                    });
                    sink.AddLine(D2D_POINT_2F {
                        x: cx - 0.5,
                        y: cy + 4.5,
                    });
                    sink.AddLine(D2D_POINT_2F {
                        x: cx - 5.0,
                        y: cy,
                    });
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    let _ = sink.Close();
                    renderer.rt.DrawGeometry(
                        &body,
                        &renderer.brush,
                        1.5,
                        &renderer.round_stroke,
                    );
                }
            }
            if let Ok(nib) = renderer.factory.CreatePathGeometry() {
                if let Ok(sink) = nib.Open() {
                    sink.BeginFigure(
                        D2D_POINT_2F {
                            x: cx - 5.0,
                            y: cy,
                        },
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    sink.AddLine(D2D_POINT_2F {
                        x: cx - 0.5,
                        y: cy + 4.5,
                    });
                    sink.AddLine(D2D_POINT_2F {
                        x: cx - 4.0,
                        y: cy + 5.0,
                    });
                    sink.AddLine(D2D_POINT_2F {
                        x: cx - 6.5,
                        y: cy + 2.5,
                    });
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    let _ = sink.Close();
                    renderer.rt.FillGeometry(&nib, &renderer.brush, None);
                }
            }
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 6.0,
                    y: cy + 6.5,
                },
                D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy + 6.5,
                },
                &renderer.brush,
                2.2,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Tool(AnnotationTool::Mosaic) => {
            let s = 4.2f32;
            let x0 = cx - s * 1.5;
            let y0 = cy - s * 1.5;
            for row in 0..3 {
                for col in 0..3 {
                    if (row + col) % 2 == 0 {
                        let rx = x0 + col as f32 * s;
                        let ry = y0 + row as f32 * s;
                        renderer
                            .rt
                            .FillRectangle(&rect_f(rx, ry, rx + s, ry + s), &renderer.brush);
                    }
                }
            }
        }
        ToolbarAction::Tool(AnnotationTool::Text) => {
            let wide = to_wide("T");
            renderer.rt.DrawText(
                &wide,
                &renderer.ui_text_bold_center,
                &r,
                &renderer.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        ToolbarAction::Tool(AnnotationTool::StepNumber) => {
            let ell = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: 7.5,
                radiusY: 7.5,
            };
            renderer.rt.DrawEllipse(&ell, &renderer.brush, 1.4, None);
            let wide = to_wide("1");
            renderer.rt.DrawText(
                &wide,
                &renderer.ui_text_center,
                &r,
                &renderer.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        ToolbarAction::StrokeWidth => {
            let rad = if active_stroke <= 2.5 {
                2.5
            } else if active_stroke <= 5.0 {
                4.2
            } else {
                6.0
            };
            let ell = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: rad,
                radiusY: rad,
            };
            renderer.rt.FillEllipse(&ell, &renderer.brush);
        }
        ToolbarAction::Undo => {
            // Left-pointing undo chevron + shaft
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 5.5, y: cy },
                D2D_POINT_2F { x: cx + 5.5, y: cy },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 5.5, y: cy },
                D2D_POINT_2F {
                    x: cx - 1.0,
                    y: cy - 4.2,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 5.5, y: cy },
                D2D_POINT_2F {
                    x: cx - 1.0,
                    y: cy + 4.2,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Redo => {
            // Right-pointing redo chevron + shaft
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 5.5, y: cy },
                D2D_POINT_2F { x: cx + 5.5, y: cy },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 5.5, y: cy },
                D2D_POINT_2F {
                    x: cx + 1.0,
                    y: cy - 4.2,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 5.5, y: cy },
                D2D_POINT_2F {
                    x: cx + 1.0,
                    y: cy + 4.2,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Ai => {
            renderer.rt.DrawText(
                &to_wide("AI"),
                &renderer.ui_text_center,
                &r,
                &renderer.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        ToolbarAction::Ocr => {
            // Crisp 4-corner scanner brackets surrounding centered "文" glyph.
            let b = 8.5f32;
            let arm = 3.2f32;
            let corners = [
                // Top-left
                (cx - b, cy - b, cx - b + arm, cy - b),
                (cx - b, cy - b, cx - b, cy - b + arm),
                // Top-right
                (cx + b, cy - b, cx + b - arm, cy - b),
                (cx + b, cy - b, cx + b, cy - b + arm),
                // Bottom-left
                (cx - b, cy + b, cx - b + arm, cy + b),
                (cx - b, cy + b, cx - b, cy + b - arm),
                // Bottom-right
                (cx + b, cy + b, cx + b - arm, cy + b),
                (cx + b, cy + b, cx + b, cy + b - arm),
            ];
            for (x0, y0, x1, y1) in corners {
                renderer.rt.DrawLine(
                    D2D_POINT_2F { x: x0, y: y0 },
                    D2D_POINT_2F { x: x1, y: y1 },
                    &renderer.brush,
                    1.4,
                    &renderer.round_stroke,
                );
            }
            let wide = to_wide("文");
            renderer.rt.DrawText(
                &wide,
                &renderer.ui_text_center,
                &r,
                &renderer.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        ToolbarAction::Translate => {
            // Centered "译" glyph flanked by opposing top/bottom translation swap arrows.
            let y_top = cy - 9.0;
            let y_bot = cy + 9.0;
            // Top right-pointing swap bar
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 5.5, y: y_top },
                D2D_POINT_2F { x: cx + 5.5, y: y_top },
                &renderer.brush,
                1.3,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 3.0, y: y_top - 2.0 },
                D2D_POINT_2F { x: cx + 5.5, y: y_top },
                &renderer.brush,
                1.3,
                &renderer.round_stroke,
            );
            // Bottom left-pointing swap bar
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 5.5, y: y_bot },
                D2D_POINT_2F { x: cx - 5.5, y: y_bot },
                &renderer.brush,
                1.3,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 3.0, y: y_bot + 2.0 },
                D2D_POINT_2F { x: cx - 5.5, y: y_bot },
                &renderer.brush,
                1.3,
                &renderer.round_stroke,
            );
            let wide = to_wide("译");
            renderer.rt.DrawText(
                &wide,
                &renderer.ui_text_center,
                &r,
                &renderer.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        ToolbarAction::ScrollCapture => {
            // Vertical double-headed scroll arrow flanked by subtle page side rails.
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx, y: cy - 7.5 },
                D2D_POINT_2F { x: cx, y: cy + 7.5 },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            // Top chevron
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 3.5, y: cy - 4.0 },
                D2D_POINT_2F { x: cx, y: cy - 7.5 },
                &renderer.brush,
                1.6,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 3.5, y: cy - 4.0 },
                D2D_POINT_2F { x: cx, y: cy - 7.5 },
                &renderer.brush,
                1.6,
                &renderer.round_stroke,
            );
            // Bottom chevron
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 3.5, y: cy + 4.0 },
                D2D_POINT_2F { x: cx, y: cy + 7.5 },
                &renderer.brush,
                1.6,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 3.5, y: cy + 4.0 },
                D2D_POINT_2F { x: cx, y: cy + 7.5 },
                &renderer.brush,
                1.6,
                &renderer.round_stroke,
            );
            // Left and right scroll-frame rails
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx - 7.0, y: cy - 5.5 },
                D2D_POINT_2F { x: cx - 7.0, y: cy + 5.5 },
                &renderer.brush,
                1.3,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx + 7.0, y: cy - 5.5 },
                D2D_POINT_2F { x: cx + 7.0, y: cy + 5.5 },
                &renderer.brush,
                1.3,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Save => {
            // Download tray + down arrow
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx, y: cy - 6.0 },
                D2D_POINT_2F { x: cx, y: cy + 2.5 },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 3.5,
                    y: cy - 0.5,
                },
                D2D_POINT_2F { x: cx, y: cy + 2.8 },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + 3.5,
                    y: cy - 0.5,
                },
                D2D_POINT_2F { x: cx, y: cy + 2.8 },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 6.0,
                    y: cy + 6.0,
                },
                D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy + 6.0,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Pin => {
            // Pushpin icon
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 4.5,
                    y: cy - 5.5,
                },
                D2D_POINT_2F {
                    x: cx + 4.5,
                    y: cy - 5.5,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 3.0,
                    y: cy - 5.5,
                },
                D2D_POINT_2F {
                    x: cx - 3.0,
                    y: cy + 0.5,
                },
                &renderer.brush,
                1.5,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + 3.0,
                    y: cy - 5.5,
                },
                D2D_POINT_2F {
                    x: cx + 3.0,
                    y: cy + 0.5,
                },
                &renderer.brush,
                1.5,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 5.5,
                    y: cy + 1.0,
                },
                D2D_POINT_2F {
                    x: cx + 5.5,
                    y: cy + 1.0,
                },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F { x: cx, y: cy + 1.0 },
                D2D_POINT_2F { x: cx, y: cy + 6.5 },
                &renderer.brush,
                1.7,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Copy => {
            // Checkmark icon (green tint when not hovered)
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 6.0,
                    y: cy + 0.5,
                },
                D2D_POINT_2F {
                    x: cx - 1.5,
                    y: cy + 5.0,
                },
                &renderer.brush,
                2.0,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 1.5,
                    y: cy + 5.0,
                },
                D2D_POINT_2F {
                    x: cx + 6.5,
                    y: cy - 4.5,
                },
                &renderer.brush,
                2.0,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Close => {
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 5.0,
                    y: cy - 5.0,
                },
                D2D_POINT_2F {
                    x: cx + 5.0,
                    y: cy + 5.0,
                },
                &renderer.brush,
                1.8,
                &renderer.round_stroke,
            );
            renderer.rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + 5.0,
                    y: cy - 5.0,
                },
                D2D_POINT_2F {
                    x: cx - 5.0,
                    y: cy + 5.0,
                },
                &renderer.brush,
                1.8,
                &renderer.round_stroke,
            );
        }
        ToolbarAction::Tool(AnnotationTool::Select) | ToolbarAction::Color(_) => {}
    }
}

unsafe fn draw_magnifier(
    renderer: &D2DRenderer,
    state: &OverlayRenderState<'_>,
    screen_bounds: RectI,
) {
    let layout = MagnifierLayout::compute(state.cursor, screen_bounds);
    let bg_rr = D2D1_ROUNDED_RECT {
        rect: rect_i_to_d2d(layout.bounds),
        radiusX: 6.0,
        radiusY: 6.0,
    };
    renderer.set_brush_rgba(0.09, 0.09, 0.11, 0.94);
    renderer.rt.FillRoundedRectangle(&bg_rr, &renderer.brush);
    renderer.set_brush_rgba(1.0, 1.0, 1.0, 0.22);
    renderer
        .rt
        .DrawRoundedRectangle(&bg_rr, &renderer.brush, 1.0, None);

    // 15x15 nearest-neighbor pixel blocks zoomed 8x.
    let half = MAG_CELLS / 2;
    let gx0 = layout.grid_rect.left as f32;
    let gy0 = layout.grid_rect.top as f32;
    let scale = MAG_SCALE as f32;

    for row in 0..MAG_CELLS {
        let sy = state.cursor.y + (row - half);
        for col in 0..MAG_CELLS {
            let sx = state.cursor.x + (col - half);
            let px = state
                .screen
                .sample_pixel(sx, sy)
                .unwrap_or(ColorRgba::BLACK);
            renderer.set_brush_color(ColorRgba::rgb(px.r, px.g, px.b));
            let x = gx0 + col as f32 * scale;
            let y = gy0 + row as f32 * scale;
            renderer
                .rt
                .FillRectangle(&rect_f(x, y, x + scale, y + scale), &renderer.brush);
        }
    }

    // Crisp outer border around the pixel grid.
    renderer.set_brush_rgba(1.0, 1.0, 1.0, 0.25);
    let gr = rect_i_to_d2d(layout.grid_rect);
    renderer.rt.DrawRectangle(&gr, &renderer.brush, 1.0, None);

    // Center crosshair lines and center pixel highlight box.
    let center_x = gx0 + half as f32 * scale;
    let center_y = gy0 + half as f32 * scale;
    let mid_x = center_x + scale * 0.5;
    let mid_y = center_y + scale * 0.5;

    renderer.set_brush_rgba(0.0, 0.72, 1.0, 0.75);
    renderer.rt.DrawLine(
        D2D_POINT_2F { x: gx0, y: mid_y },
        D2D_POINT_2F {
            x: center_x,
            y: mid_y,
        },
        &renderer.brush,
        1.0,
        None,
    );
    renderer.rt.DrawLine(
        D2D_POINT_2F {
            x: center_x + scale,
            y: mid_y,
        },
        D2D_POINT_2F {
            x: gx0 + MAG_GRID_SIZE as f32,
            y: mid_y,
        },
        &renderer.brush,
        1.0,
        None,
    );
    renderer.rt.DrawLine(
        D2D_POINT_2F { x: mid_x, y: gy0 },
        D2D_POINT_2F {
            x: mid_x,
            y: center_y,
        },
        &renderer.brush,
        1.0,
        None,
    );
    renderer.rt.DrawLine(
        D2D_POINT_2F {
            x: mid_x,
            y: center_y + scale,
        },
        D2D_POINT_2F {
            x: mid_x,
            y: gy0 + MAG_GRID_SIZE as f32,
        },
        &renderer.brush,
        1.0,
        None,
    );

    renderer.set_brush_color(ColorRgba::rgb(0x00, 0xB4, 0xFF));
    renderer.rt.DrawRectangle(
        &rect_f(
            center_x - 0.5,
            center_y - 0.5,
            center_x + scale + 0.5,
            center_y + scale + 0.5,
        ),
        &renderer.brush,
        1.5,
        None,
    );

    // Info panel: swatch, (x, y), color readout, shortcut hint.
    let center_color = state
        .screen
        .sample_pixel(state.cursor.x, state.cursor.y)
        .unwrap_or(ColorRgba::BLACK);

    let ix = layout.info_rect.left as f32 + 8.0;
    let iy = layout.info_rect.top as f32 + 5.0;
    let ir = layout.info_rect.right as f32 - 6.0;

    // Color swatch
    let swatch_rect = rect_f(ix, iy + 2.0, ix + 12.0, iy + 14.0);
    renderer.set_brush_color(ColorRgba::rgb(
        center_color.r,
        center_color.g,
        center_color.b,
    ));
    renderer.rt.FillRectangle(&swatch_rect, &renderer.brush);
    renderer.set_brush_rgba(1.0, 1.0, 1.0, 0.75);
    renderer
        .rt
        .DrawRectangle(&swatch_rect, &renderer.brush, 1.0, None);

    // Coordinate readout in virtual-screen coordinates.
    let vx = state.screen.origin_x.saturating_add(state.cursor.x);
    let vy = state.screen.origin_y.saturating_add(state.cursor.y);
    let coord_str = format!("({vx}, {vy})");
    let coord_wide = to_wide(&coord_str);
    renderer.set_brush_color(ColorRgba::WHITE);
    renderer.rt.DrawText(
        &coord_wide,
        &renderer.ui_text_format,
        &rect_f(ix + 17.0, iy, ir, iy + 16.0),
        &renderer.brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // Color readout (#RRGGBB or R, G, B)
    let color_str = if state.show_hex {
        center_color.to_hex()
    } else {
        center_color.to_rgb_string()
    };
    let color_wide = to_wide(&color_str);
    renderer.set_brush_color(ColorRgba::rgb(0x8E, 0xD1, 0xFF));
    renderer.rt.DrawText(
        &color_wide,
        &renderer.ui_text_format,
        &rect_f(ix, iy + 16.0, ir, iy + 32.0),
        &renderer.brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // Shortcut hint
    let hint_text = magnifier_hint_text(state.config);
    let hint_wide = to_wide(&hint_text);
    renderer.set_brush_rgba(0.72, 0.74, 0.78, 0.95);
    renderer.rt.DrawText(
        &hint_wide,
        &renderer.ui_small_format,
        &rect_f(ix, iy + 33.0, ir, iy + 48.0),
        &renderer.brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

unsafe fn draw_top_banner(renderer: &D2DRenderer, text: &str, screen_bounds: RectI) {
    let (tw, _th) = renderer.measure_text(text, &renderer.ui_text_bold_center, 800.0, 32.0);
    let banner_w = (tw.ceil() as i32 + 32).max(200);
    let banner_h = 34i32;
    let rect = compute_banner_rect(banner_w, banner_h, screen_bounds);
    let rr = D2D1_ROUNDED_RECT {
        rect: rect_i_to_d2d(rect),
        radiusX: 8.0,
        radiusY: 8.0,
    };

    renderer.set_brush_rgba(0.08, 0.10, 0.14, 0.92);
    renderer.rt.FillRoundedRectangle(&rr, &renderer.brush);
    renderer.set_brush_rgba(0.22, 0.74, 0.97, 0.85);
    renderer
        .rt
        .DrawRoundedRectangle(&rr, &renderer.brush, 1.2, None);

    let wide = to_wide(text);
    renderer.set_brush_color(ColorRgba::WHITE);
    renderer.rt.DrawText(
        &wide,
        &renderer.ui_text_bold_center,
        &rr.rect,
        &renderer.brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_handles_geometry_and_hit_test() {
        let sel = RectI::new(100, 200, 300, 400);
        let handles = handle_rects(sel);
        assert_eq!(handles.len(), 8);
        for (_, r) in handles {
            assert_eq!(r.width(), HANDLE_SIZE);
            assert_eq!(r.height(), HANDLE_SIZE);
        }

        // Exact corners and edge midpoints hit their respective handles
        assert_eq!(hit_test_handle(sel, 100, 200, 2), Some(ResizeHandle::TopLeft));
        assert_eq!(hit_test_handle(sel, 200, 200, 2), Some(ResizeHandle::Top));
        assert_eq!(hit_test_handle(sel, 300, 200, 2), Some(ResizeHandle::TopRight));
        assert_eq!(hit_test_handle(sel, 300, 300, 2), Some(ResizeHandle::Right));
        assert_eq!(hit_test_handle(sel, 300, 400, 2), Some(ResizeHandle::BottomRight));
        assert_eq!(hit_test_handle(sel, 200, 400, 2), Some(ResizeHandle::Bottom));
        assert_eq!(hit_test_handle(sel, 100, 400, 2), Some(ResizeHandle::BottomLeft));
        assert_eq!(hit_test_handle(sel, 100, 300, 2), Some(ResizeHandle::Left));

        // Center of selection does not hit any handle
        assert_eq!(hit_test_handle(sel, 200, 300, 2), None);
    }

    #[test]
    fn toolbar_placement_below_above_inside_and_hit_test() {
        let screen = RectI::new(0, 0, 1920, 1080);

        // Normal selection: toolbar should appear below selection
        let sel = RectI::new(400, 200, 1100, 600);
        let tb = ToolbarLayout::compute(sel, screen);
        assert!(tb.bounds.top >= sel.bottom);
        assert!(tb.bounds.right <= screen.right);
        assert!(tb.bounds.left >= screen.left);
        assert_eq!(tb.separators.len(), 4);

        // Every button must be inside toolbar bounds and hit-testable at its center
        assert!(!tb.buttons.is_empty());
        for btn in &tb.buttons {
            let cx = (btn.rect.left + btn.rect.right) / 2;
            let cy = (btn.rect.top + btn.rect.bottom) / 2;
            assert!(tb.contains(cx, cy));
            assert_eq!(tb.hit_test(cx, cy), Some(btn.action));
        }

        // Selection touching bottom edge: toolbar should flip above selection
        let bottom_sel = RectI::new(400, 700, 1100, 1070);
        let tb_above = ToolbarLayout::compute(bottom_sel, screen);
        assert!(tb_above.bounds.bottom <= bottom_sel.top);
        assert!(tb_above.bounds.top >= screen.top);

        // Full-screen selection: toolbar should sit inside near bottom
        let full_sel = RectI::new(0, 0, 1920, 1080);
        let tb_inside = ToolbarLayout::compute(full_sel, screen);
        assert!(tb_inside.bounds.top >= screen.top);
        assert!(tb_inside.bounds.bottom <= screen.bottom);

        // Narrow left-edge selection: toolbar should clamp left >= screen.left
        let left_sel = RectI::new(0, 100, 80, 200);
        let tb_left = ToolbarLayout::compute(left_sel, screen);
        assert!(tb_left.bounds.left >= screen.left);
        assert!(tb_left.bounds.right <= screen.right);
    }

    #[test]
    fn magnifier_auto_flips_away_from_screen_edges() {
        let screen = RectI::new(0, 0, 1920, 1080);

        // Center cursor: bottom-right of cursor
        let m_center = MagnifierLayout::compute(PointI::new(500, 500), screen);
        assert!(m_center.bounds.left > 500);
        assert!(m_center.bounds.top > 500);
        assert_eq!(m_center.grid_rect.width(), MAG_GRID_SIZE);
        assert_eq!(m_center.grid_rect.height(), MAG_GRID_SIZE);

        // Bottom-right corner cursor: flips to top-left of cursor and stays in bounds
        let m_corner = MagnifierLayout::compute(PointI::new(1910, 1070), screen);
        assert!(m_corner.bounds.right <= screen.right);
        assert!(m_corner.bounds.bottom <= screen.bottom);
        assert!(m_corner.bounds.left < 1910);
        assert!(m_corner.bounds.top < 1070);
    }

    #[test]
    fn toolbar_includes_highlighter_and_chinese_tooltips() {
        let screen = RectI::new(0, 0, 1920, 1080);
        let sel = RectI::new(400, 200, 1200, 600);
        let tb = ToolbarLayout::compute(sel, screen);

        let hl_btn = tb
            .buttons
            .iter()
            .find(|b| b.action == ToolbarAction::Tool(AnnotationTool::Highlighter))
            .expect("highlighter button should exist in toolbar");
        assert_eq!(hl_btn.label, "荧光笔");
        let cx = (hl_btn.rect.left + hl_btn.rect.right) / 2;
        let cy = (hl_btn.rect.top + hl_btn.rect.bottom) / 2;
        assert_eq!(
            tb.hit_test(cx, cy),
            Some(ToolbarAction::Tool(AnnotationTool::Highlighter))
        );

        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Rect)), "矩形");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Ellipse)), "椭圆");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Line)), "直线");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Arrow)), "箭头");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Brush)), "画笔");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Highlighter)), "荧光笔");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Mosaic)), "马赛克");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::Text)), "文字");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Tool(AnnotationTool::StepNumber)), "序号");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Color(0)), "颜色");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::StrokeWidth), "线宽");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Undo), "撤销 (Ctrl+Z)");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Redo), "重做 (Ctrl+Y)");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Ocr), "OCR 文字识别 (O)");
        assert_eq!(
            toolbar_tooltip_text(ToolbarAction::Translate),
            "OCR 并翻译 (T)"
        );
        assert_eq!(
            toolbar_tooltip_text(ToolbarAction::ScrollCapture),
            "滚动长截图 (L)"
        );
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Save), "保存 (Ctrl+S)");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Pin), "贴图 (Ctrl+T)");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Copy), "复制 (Ctrl+C)");
        assert_eq!(toolbar_tooltip_text(ToolbarAction::Close), "取消 (Esc)");

        let custom = AppConfig {
            ocr_hotkey: "Alt+O".to_string(),
            translate_hotkey: "Alt+T".to_string(),
            overlay_scroll_hotkey: "Alt+L".to_string(),
            copy_color_hotkey: "Alt+C".to_string(),
            overlay_copy_hotkey: "Ctrl+Shift+C".to_string(),
            overlay_save_hotkey: "Ctrl+Shift+S".to_string(),
            overlay_pin_hotkey: "Ctrl+P".to_string(),
            undo_hotkey: "Ctrl+U".to_string(),
            redo_hotkey: "Ctrl+R".to_string(),
            ..Default::default()
        };
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Ocr, &custom),
            "OCR 文字识别 (Alt+O)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Translate, &custom),
            "OCR 并翻译 (Alt+T)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::ScrollCapture, &custom),
            "滚动长截图 (Alt+L)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Copy, &custom),
            "复制 (Ctrl+Shift+C)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Save, &custom),
            "保存 (Ctrl+Shift+S)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Pin, &custom),
            "贴图 (Ctrl+P)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Undo, &custom),
            "撤销 (Ctrl+U)"
        );
        assert_eq!(
            toolbar_tooltip_text_with_config(ToolbarAction::Redo, &custom),
            "重做 (Ctrl+R)"
        );
        assert_eq!(
            magnifier_hint_text(&custom),
            "[Alt+C] 复制色值  [Shift] 切换格式"
        );

        // Verify the smart-action buttons exist and are hit-testable
        for expected in [
            ToolbarAction::Ocr,
            ToolbarAction::Translate,
            ToolbarAction::Ai,
            ToolbarAction::ScrollCapture,
        ] {
            let btn = tb
                .buttons
                .iter()
                .find(|b| b.action == expected)
                .expect("smart action button should exist in toolbar");
            let cx = (btn.rect.left + btn.rect.right) / 2;
            let cy = (btn.rect.top + btn.rect.bottom) / 2;
            assert_eq!(tb.hit_test(cx, cy), Some(expected));
        }
    }

    #[test]
    fn banner_rect_is_centered_and_clamped_to_screen() {
        let screen = RectI::new(0, 0, 1920, 1080);
        let r = compute_banner_rect(360, 34, screen);
        assert_eq!(r.width(), 360);
        assert_eq!(r.height(), 34);
        assert_eq!((r.left + r.right) / 2, 960);
        assert!(r.top >= screen.top && r.bottom <= screen.bottom);

        // Oversized banner on tiny screen clamps inside screen bounds
        let tiny = RectI::new(0, 0, 200, 100);
        let clamped = compute_banner_rect(400, 34, tiny);
        assert!(clamped.left >= tiny.left && clamped.right <= tiny.right);
        assert!(clamped.top >= tiny.top && clamped.bottom <= tiny.bottom);
    }

    #[test]
    fn tooltip_rect_prefers_above_flips_below_and_clamps_horizontally() {
        let screen = RectI::new(0, 0, 1920, 1080);

        // Toolbar in middle of screen -> tooltip sits above toolbar
        let tb_mid = RectI::from_xywh(500, 500, 600, 38);
        let btn_mid = RectI::from_xywh(520, 505, 28, 28);
        let tip_above = compute_tooltip_rect(btn_mid, tb_mid, 80, 22, screen);
        assert!(tip_above.bottom <= tb_mid.top);
        assert!(tip_above.top >= screen.top);

        // Toolbar near top edge -> tooltip flips below toolbar
        let tb_top = RectI::from_xywh(500, 6, 600, 38);
        let btn_top = RectI::from_xywh(520, 11, 28, 28);
        let tip_below = compute_tooltip_rect(btn_top, tb_top, 80, 22, screen);
        assert!(tip_below.top >= tb_top.bottom);
        assert!(tip_below.bottom <= screen.bottom);

        // Button near right screen edge -> tooltip clamps inside right bound
        let btn_right = RectI::from_xywh(1890, 505, 28, 28);
        let tip_clamped = compute_tooltip_rect(btn_right, tb_mid, 100, 22, screen);
        assert!(tip_clamped.right <= screen.right);
        assert!(tip_clamped.left >= screen.left);
    }
}
