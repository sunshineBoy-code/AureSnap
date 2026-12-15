//! Vector annotation model, undo/redo history, and CPU rasterization.

mod edit;
pub mod raster;
use edit::Change;

pub use raster::composite_annotations;
pub(crate) use raster::mosaic_spans;

use crate::types::{ColorRgba, PointF};

/// Default opacity applied to translucent highlighter strokes.
pub const HIGHLIGHTER_ALPHA: f32 = 0.38;

/// Computes the physical stroke width for a highlighter from the active base stroke width.
#[inline]
pub fn highlighter_width(stroke_width: f32) -> f32 {
    (stroke_width * 4.5).max(14.0)
}

/// Computes the brush radius for a mosaic stroke from the base stroke width and block size.
#[inline]
pub fn mosaic_radius(stroke_width: f32, block_size: u32) -> f32 {
    (stroke_width * 3.0).max(block_size.max(2) as f32).max(12.0)
}

/// Computes the font size in pixels for a step-number badge of `radius` and digit count `digits`.
#[inline]
pub fn step_number_font_size(radius: f32, digits: usize) -> f32 {
    let scale = match digits {
        0 | 1 => 1.25,
        2 => 1.05,
        _ => 0.85,
    };
    (radius.max(8.0) * scale).max(10.0)
}

/// Active annotation drawing tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTool {
    Select,
    Rect,
    Ellipse,
    Line,
    Arrow,
    Brush,
    Highlighter,
    Mosaic,
    Text,
    StepNumber,
}

/// Geometry and tool-specific payload of a single annotation.
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationKind {
    Rect {
        start: PointF,
        end: PointF,
    },
    Ellipse {
        start: PointF,
        end: PointF,
    },
    Line {
        start: PointF,
        end: PointF,
    },
    Arrow {
        start: PointF,
        end: PointF,
    },
    Brush {
        points: Vec<PointF>,
    },
    Highlighter {
        points: Vec<PointF>,
    },
    Mosaic {
        points: Vec<PointF>,
        block_size: u32,
    },
    Text {
        pos: PointF,
        text: String,
        font_size: f32,
    },
    StepNumber {
        pos: PointF,
        number: u32,
        radius: f32,
    },
}

/// Styled annotation item combining geometry, color, and stroke width.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationItem {
    pub kind: AnnotationKind,
    pub color: ColorRgba,
    pub stroke_width: f32,
}

impl AnnotationItem {
    /// Returns `true` if the item carries no meaningful geometry or text and should be discarded.
    fn is_degenerate(&self) -> bool {
        const MIN_SPAN: f32 = 1.0;
        match &self.kind {
            AnnotationKind::Rect { start, end } | AnnotationKind::Ellipse { start, end } => {
                (end.x - start.x).abs() < MIN_SPAN && (end.y - start.y).abs() < MIN_SPAN
            }
            AnnotationKind::Line { start, end } | AnnotationKind::Arrow { start, end } => {
                (end.x - start.x).hypot(end.y - start.y) < MIN_SPAN
            }
            AnnotationKind::Brush { points }
            | AnnotationKind::Highlighter { points }
            | AnnotationKind::Mosaic { points, .. } => points.is_empty(),
            AnnotationKind::Text { text, .. } => text.trim().is_empty(),
            AnnotationKind::StepNumber { .. } => false,
        }
    }
}

/// Document holding committed annotations, an optional in-progress item, and undo/redo history.
#[derive(Debug, Default, Clone)]
pub struct AnnotationDoc {
    items: Vec<AnnotationItem>,
    undo_stack: Vec<Change>,
    redo_stack: Vec<Change>,
    selected: Option<usize>,
    original: Option<AnnotationItem>,
    text_index: Option<usize>,
    active: Option<AnnotationItem>,
}

impl AnnotationDoc {
    /// Creates an empty annotation document.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns all committed annotations in draw order.
    pub fn items(&self) -> &[AnnotationItem] {
        &self.items
    }

    /// Returns the currently active (in-progress) annotation, if any.
    pub fn active(&self) -> Option<&AnnotationItem> {
        self.active.as_ref()
    }

    /// Returns a mutable reference to the currently active annotation, if any.
    pub fn active_mut(&mut self) -> Option<&mut AnnotationItem> {
        self.active.as_mut()
    }

    /// Starts a new in-progress annotation, replacing any previous uncommitted active item.
    pub fn begin_item(&mut self, item: AnnotationItem) {
        self.active = Some(item);
    }

    /// Commits the active annotation into the document and clears the redo stack.
    /// Degenerate items (such as empty text or zero-length shapes) are discarded without
    /// modifying the committed items or redo history.
    pub fn commit_active(&mut self) {
        if let Some(item) = self.active.take() {
            if !item.is_degenerate() {
                self.push(item);
            }
        }
    }

    /// Discards the currently active annotation without committing it.
    pub fn cancel_active(&mut self) {
        self.active = None;
    }

    /// Directly appends an annotation item and clears the redo stack.
    pub fn push(&mut self, item: AnnotationItem) {
        self.apply(Change::Insert(self.items.len(), item));
    }

    /// Undoes the most recently committed annotation. Returns `true` if an item was undone.
    pub fn undo(&mut self) -> bool {
        self.end_move();
        let Some(change) = self.undo_stack.pop() else {
            return false;
        };
        self.selected = None;
        self.redo_stack.push(change.run(&mut self.items));
        true
    }
    pub fn redo(&mut self) -> bool {
        self.end_move();
        let Some(change) = self.redo_stack.pop() else {
            return false;
        };
        self.selected = None;
        self.undo_stack.push(change.run(&mut self.items));
        true
    }

    /// Returns `true` if at least one committed annotation can be undone.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns `true` if at least one undone annotation can be redone.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Deleting a middle step must not reuse a number still visible.
    pub fn next_step_number(&self) -> u32 {
        self.items.iter().filter_map(|item| match item.kind {
            AnnotationKind::StepNumber { number, .. } => Some(number),
            _ => None,
        }).max().unwrap_or(0).saturating_add(1)
    }

    /// Clears all committed items, redo history, and any active item.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rect() -> AnnotationItem {
        AnnotationItem {
            kind: AnnotationKind::Rect {
                start: PointF::new(10.0, 10.0),
                end: PointF::new(50.0, 40.0),
            },
            color: ColorRgba::RED,
            stroke_width: 3.0,
        }
    }

    fn sample_step(n: u32) -> AnnotationItem {
        AnnotationItem {
            kind: AnnotationKind::StepNumber {
                pos: PointF::new(20.0, 20.0),
                number: n,
                radius: 14.0,
            },
            color: ColorRgba::RED,
            stroke_width: 2.0,
        }
    }

    #[test]
    fn undo_redo_stack_behavior() {
        let mut doc = AnnotationDoc::new();
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert!(!doc.undo());
        assert!(!doc.redo());

        let r1 = sample_rect();
        let r2 = AnnotationItem {
            kind: AnnotationKind::Line {
                start: PointF::new(0.0, 0.0),
                end: PointF::new(30.0, 0.0),
            },
            color: ColorRgba::BLUE,
            stroke_width: 2.0,
        };

        doc.push(r1.clone());
        doc.push(r2.clone());
        assert_eq!(doc.items().len(), 2);
        assert!(doc.can_undo());
        assert!(!doc.can_redo());

        assert!(doc.undo());
        assert_eq!(doc.items(), std::slice::from_ref(&r1));
        assert!(doc.can_redo());

        assert!(doc.undo());
        assert!(doc.items().is_empty());
        assert!(!doc.can_undo());
        assert!(!doc.undo());

        assert!(doc.redo());
        assert_eq!(doc.items(), std::slice::from_ref(&r1));
        assert!(doc.can_redo());

        // Pushing a new item clears the redo stack.
        doc.push(sample_step(1));
        assert!(!doc.can_redo());
        assert!(!doc.redo());
        assert_eq!(doc.items().len(), 2);

        doc.clear();
        assert!(doc.items().is_empty());
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert!(doc.active().is_none());
    }

    #[test]
    fn next_step_number_counts_existing_steps() {
        let mut doc = AnnotationDoc::new();
        assert_eq!(doc.next_step_number(), 1);

        doc.push(sample_rect());
        assert_eq!(doc.next_step_number(), 1);

        doc.push(sample_step(1));
        assert_eq!(doc.next_step_number(), 2);

        doc.push(sample_step(2));
        assert_eq!(doc.next_step_number(), 3);

        assert!(doc.undo());
        assert_eq!(doc.next_step_number(), 2);

        assert!(doc.redo());
        assert_eq!(doc.next_step_number(), 3);
    }

    #[test]
    fn active_item_lifecycle_and_degenerate_rejection() {
        let mut doc = AnnotationDoc::new();
        doc.push(sample_rect());
        assert!(doc.undo());
        assert!(doc.can_redo());

        // Degenerate zero-size rect should be ignored and NOT clear redo stack.
        doc.begin_item(AnnotationItem {
            kind: AnnotationKind::Rect {
                start: PointF::new(10.0, 10.0),
                end: PointF::new(10.2, 10.1),
            },
            color: ColorRgba::RED,
            stroke_width: 2.0,
        });
        assert!(doc.active().is_some());
        doc.commit_active();
        assert!(doc.active().is_none());
        assert!(doc.items().is_empty());
        assert!(doc.can_redo());

        // Degenerate zero-length line.
        doc.begin_item(AnnotationItem {
            kind: AnnotationKind::Line {
                start: PointF::new(5.0, 5.0),
                end: PointF::new(5.0, 5.0),
            },
            color: ColorRgba::GREEN,
            stroke_width: 2.0,
        });
        doc.commit_active();
        assert!(doc.items().is_empty());

        // Degenerate whitespace-only text.
        doc.begin_item(AnnotationItem {
            kind: AnnotationKind::Text {
                pos: PointF::new(10.0, 10.0),
                text: "   \t\n ".to_string(),
                font_size: 16.0,
            },
            color: ColorRgba::BLACK,
            stroke_width: 1.0,
        });
        doc.commit_active();
        assert!(doc.items().is_empty());

        // Degenerate empty brush.
        doc.begin_item(AnnotationItem {
            kind: AnnotationKind::Brush { points: Vec::new() },
            color: ColorRgba::RED,
            stroke_width: 4.0,
        });
        doc.commit_active();
        assert!(doc.items().is_empty());

        // Degenerate empty highlighter.
        doc.begin_item(AnnotationItem {
            kind: AnnotationKind::Highlighter { points: Vec::new() },
            color: ColorRgba::YELLOW,
            stroke_width: 4.0,
        });
        doc.commit_active();
        assert!(doc.items().is_empty());

        // Cancel active discards without committing.
        doc.begin_item(sample_rect());
        if let Some(active) = doc.active_mut() {
            active.color = ColorRgba::BLUE;
        }
        assert_eq!(doc.active().unwrap().color, ColorRgba::BLUE);
        doc.cancel_active();
        assert!(doc.active().is_none());
        assert!(doc.items().is_empty());

        // Valid commit moves item into items and clears redo stack.
        doc.begin_item(sample_rect());
        doc.commit_active();
        assert_eq!(doc.items().len(), 1);
        assert!(!doc.can_redo());
    }

    #[test]
    fn highlighter_width_enforces_minimum_and_scales() {
        assert_eq!(highlighter_width(2.0), 14.0);
        assert_eq!(highlighter_width(3.0), 14.0);
        assert!((highlighter_width(4.0) - 18.0).abs() < 1e-5);
        assert!((highlighter_width(7.0) - 31.5).abs() < 1e-5);
    }
}
