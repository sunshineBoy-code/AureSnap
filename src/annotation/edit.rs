use super::*;
use crate::types::{PointI, RectI};

#[derive(Clone, Debug)]
pub(super) enum Change {
    Insert(usize, AnnotationItem),
    Remove(usize),
    Replace(usize, AnnotationItem),
}
impl Change {
    pub(super) fn run(self, items: &mut Vec<AnnotationItem>) -> Self {
        match self {
            Self::Insert(i, v) => {
                items.insert(i, v);
                Self::Remove(i)
            }
            Self::Remove(i) => Self::Insert(i, items.remove(i)),
            Self::Replace(i, v) => Self::Replace(i, std::mem::replace(&mut items[i], v)),
        }
    }
}
impl AnnotationItem {
    fn hit(&self, p: PointI) -> bool {
        use AnnotationKind::*;
        if !self.bounds().contains(p.x, p.y) {
            return false;
        }
        let x = p.x as f32;
        let y = p.y as f32;
        let distance = |a: PointF, b: PointF| {
            let (u, v) = (b.x - a.x, b.y - a.y);
            let t = (((x - a.x) * u + (y - a.y) * v) / (u * u + v * v).max(0.001)).clamp(0., 1.);
            (x - a.x - u * t).hypot(y - a.y - v * t)
        };
        let pad = 4. + self.stroke_width / 2.;
        match &self.kind {
            Rect { start, end } => [x - start.x, x - end.x, y - start.y, y - end.y]
                .iter()
                .any(|v| v.abs() <= pad),
            Ellipse { start, end } => {
                let rx = ((end.x - start.x).abs() / 2.).max(1.);
                let ry = ((end.y - start.y).abs() / 2.).max(1.);
                let d =
                    ((x - (start.x + end.x) / 2.) / rx).hypot((y - (start.y + end.y) / 2.) / ry);
                (d - 1.).abs() * rx.min(ry) <= pad
            }
            Line { start, end } | Arrow { start, end } => distance(*start, *end) <= pad,
            Brush { points } | Highlighter { points } | Mosaic { points, .. } => {
                let limit = match self.kind {
                    Highlighter { .. } => 4. + highlighter_width(self.stroke_width) / 2.,
                    Mosaic { block_size, .. } => 4. + mosaic_radius(self.stroke_width, block_size),
                    _ => pad,
                };
                points.len() == 1 || points.windows(2).any(|w| distance(w[0], w[1]) <= limit)
            }
            _ => true,
        }
    }
    fn bounds(&self) -> RectI {
        use AnnotationKind::*;
        let mut r = RectI::new(i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        let mut add = |p: PointF| {
            r.left = r.left.min(p.x.floor() as i32);
            r.top = r.top.min(p.y.floor() as i32);
            r.right = r.right.max(p.x.ceil() as i32);
            r.bottom = r.bottom.max(p.y.ceil() as i32);
        };
        let pad = match &self.kind {
            Rect { start, end }
            | Ellipse { start, end }
            | Line { start, end }
            | Arrow { start, end } => {
                add(*start);
                add(*end);
                self.stroke_width / 2.
            }
            Brush { points } | Highlighter { points } | Mosaic { points, .. } => {
                for p in points {
                    add(*p);
                }
                match self.kind {
                    Highlighter { .. } => highlighter_width(self.stroke_width) / 2.,
                    Mosaic { block_size, .. } => mosaic_radius(self.stroke_width, block_size),
                    _ => self.stroke_width / 2.,
                }
            }
            Text {
                pos,
                text,
                font_size,
            } => {
                add(*pos);
                let len: f32 = text
                    .chars()
                    .map(|c| if c.is_ascii() { 0.6 } else { 1. })
                    .sum();
                add(PointF::new(
                    pos.x + len * font_size,
                    pos.y + 1.4 * font_size,
                ));
                0.
            }
            StepNumber { pos, radius, .. } => {
                add(*pos);
                radius.max(8.0)
            }
        }
        .ceil() as i32
            + 4;
        RectI::new(r.left - pad, r.top - pad, r.right + pad, r.bottom + pad)
    }
    fn transform(&mut self, dx: f32, dy: f32, k: f32) {
        use AnnotationKind::*;
        let b = self.bounds();
        let (x, y) = (
            (b.left + b.right) as f32 / 2.,
            (b.top + b.bottom) as f32 / 2.,
        );
        let shift = |p: &mut PointF| {
            p.x = x + (p.x - x) * k + dx;
            p.y = y + (p.y - y) * k + dy;
        };
        match &mut self.kind {
            Rect { start, end }
            | Ellipse { start, end }
            | Line { start, end }
            | Arrow { start, end } => {
                shift(start);
                shift(end);
            }
            Brush { points } | Highlighter { points } | Mosaic { points, .. } => {
                points.iter_mut().for_each(shift)
            }
            Text { pos, font_size, .. } => {
                let new_size = (*font_size * k).clamp(10., 96.);
                if (new_size - *font_size).abs() < f32::EPSILON && k != 1. {
                    return;
                }
                let actual_k = if *font_size > 0. { new_size / *font_size } else { 1. };
                pos.x = x + (pos.x - x) * actual_k + dx;
                pos.y = y + (pos.y - y) * actual_k + dy;
                *font_size = new_size;
            }
            StepNumber { pos, radius, .. } => {
                let new_radius = (*radius * k).clamp(8., 96.);
                if (new_radius - *radius).abs() < f32::EPSILON && k != 1. {
                    return;
                }
                let actual_k = if *radius > 0. { new_radius / *radius } else { 1. };
                pos.x = x + (pos.x - x) * actual_k + dx;
                pos.y = y + (pos.y - y) * actual_k + dy;
                *radius = new_radius;
            }
        }
    }
}
impl AnnotationDoc {
    pub(super) fn apply(&mut self, change: Change) {
        self.undo_stack.push(change.run(&mut self.items));
        self.redo_stack.clear();
    }
    pub fn selected_bounds(&self) -> Option<RectI> {
        self.items.get(self.selected?).map(AnnotationItem::bounds)
    }
    pub fn deselect(&mut self) {
        self.end_move();
        self.selected = None;
    }
    pub fn select(&mut self, p: PointI) -> bool {
        self.end_move();
        self.selected = self.items.iter().rposition(|v| v.hit(p));
        self.selected.is_some()
    }
    pub fn delete_selected(&mut self) {
        self.end_move();
        if let Some(i) = self.selected.take() {
            self.apply(Change::Remove(i));
        }
    }
    pub fn style(&mut self, color: Option<ColorRgba>, width: Option<f32>) {
        self.end_move();
        if let Some(i) = self.selected {
            let before = self.items[i].clone();
            let mut v = before.clone();
            if let Some(c) = color {
                if !matches!(v.kind, AnnotationKind::Mosaic { .. }) {
                    v.color = c;
                }
            }
            if let Some(w) = width {
                if !matches!(v.kind, AnnotationKind::Text { .. } | AnnotationKind::StepNumber { .. }) {
                    v.stroke_width = w;
                }
            }
            if v != before {
                self.apply(Change::Replace(i, v));
            }
        }
    }
    pub fn transform_selected(&mut self, dx: i32, dy: i32, k: f32, area: RectI) {
        let Some(i) = self.selected else { return };
        let original = self.original.get_or_insert_with(|| self.items[i].clone());
        let mut v = original.clone();
        v.transform(dx as f32, dy as f32, k);
        let b = v.bounds();
        if k != 1.
            && (b.width() > area.width() + 8 || b.height() > area.height() + 8 || v.is_degenerate())
        {
            return;
        }
        let adjust =
            |lo: i32, hi: i32, a: i32, z: i32| 0.clamp(a - lo - 4, (z - hi + 4).max(a - lo - 4));
        v.transform(
            adjust(b.left, b.right, area.left, area.right) as f32,
            adjust(b.top, b.bottom, area.top, area.bottom) as f32,
            1.,
        );
        self.items[i] = v;
    }
    pub fn end_move(&mut self) {
        if self.text_index.is_some() {
            return;
        }
        if let (Some(i), Some(old)) = (self.selected, self.original.take()) {
            if i < self.items.len() && old != self.items[i] {
                self.undo_stack.push(Change::Replace(i, old));
                self.redo_stack.clear();
            }
        }
    }
    pub fn edit_text(&mut self) -> bool {
        self.end_move();
        let Some(i) = self.selected else { return false };
        if !matches!(self.items[i].kind, AnnotationKind::Text { .. }) {
            return false;
        }
        self.text_index = Some(i);
        self.selected = None;
        self.original = Some(self.items[i].clone());
        self.active = Some(self.items.remove(i));
        true
    }
    pub fn finish_edit(&mut self, accept: bool) -> bool {
        let Some(i) = self.text_index.take() else {
            return false;
        };
        let active = self.active.take();
        let Some(old) = self.original.take() else {
            return true;
        };
        let pos = i.min(self.items.len());
        self.items.insert(pos, old);
        if let Some(v) = active {
            if accept && v != self.items[pos] && !v.is_degenerate() {
                self.apply(Change::Replace(pos, v));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edit_and_delete_keep_order_and_undo_once() {
        let mut d = AnnotationDoc::new();
        let item = |kind| AnnotationItem {
            kind,
            color: ColorRgba::BLUE,
            stroke_width: 2.,
        };
        let start = PointF::new(20., 20.);
        let end = PointF::new(80., 80.);
        let line = item(AnnotationKind::Line { start, end });
        let rect = item(AnnotationKind::Rect { start, end });
        d.push(line.clone());
        d.push(rect.clone());
        assert!(!d.select(PointI::new(35, 60)));
        assert!(d.select(PointI::new(50, 50)));
        let area = RectI::new(0, 0, 200, 200);
        d.transform_selected(3, 0, 1., area);
        d.transform_selected(10, 0, 1., area);
        d.end_move();
        assert_ne!(d.items()[0], line);
        d.undo();
        assert_eq!(d.items()[0], line);
        d.redo();
        assert!(d.select(PointI::new(60, 50)));
        d.transform_selected(0, 0, 1.2, area);
        d.end_move();
        d.style(Some(ColorRgba::WHITE), Some(5.));
        assert_eq!(d.items()[0].stroke_width, 5.);
        d.delete_selected();
        assert_eq!(d.items(), std::slice::from_ref(&rect));
        d.undo();
        assert_eq!(d.items()[1], rect);
        d.redo();
        assert_eq!(d.items(), &[rect]);
    }
    #[test]
    fn clamped_step_number_zoom_does_not_translate_item() {
        let original = AnnotationItem {
            kind: AnnotationKind::StepNumber {
                pos: PointF::new(50., 50.),
                number: 1,
                radius: 96.,
            },
            color: ColorRgba::BLUE,
            stroke_width: 2.,
        };
        let mut item = original.clone();
        item.transform(20., -10., 2.);
        assert_eq!(item, original);
    }

    #[test]
    fn text_at_font_limit_does_not_translate_when_zoom_is_clamped() {
        let original = AnnotationItem {
            kind: AnnotationKind::Text {
                pos: PointF::new(50., 50.),
                text: "test".into(),
                font_size: 96.,
            },
            color: ColorRgba::WHITE,
            stroke_width: 2.,
        };
        let mut item = original.clone();
        item.transform(20., -10., 2.);
        assert_eq!(item, original);
    }

    #[test]
    fn unsupported_style_changes_preserve_redo_history() {
        let mut doc = AnnotationDoc::new();
        let mosaic = AnnotationItem {
            kind: AnnotationKind::Mosaic {
                points: vec![PointF::new(24., 24.)],
                block_size: 12,
            },
            color: ColorRgba::BLUE,
            stroke_width: 3.,
        };
        let rect = AnnotationItem {
            kind: AnnotationKind::Rect {
                start: PointF::new(60., 60.),
                end: PointF::new(100., 100.),
            },
            color: ColorRgba::RED,
            stroke_width: 2.,
        };
        doc.push(mosaic.clone());
        doc.push(rect.clone());
        assert!(doc.undo());
        assert!(doc.can_redo());
        assert!(doc.select(PointI::new(24, 24)));
        doc.style(Some(ColorRgba::WHITE), None);
        assert!(doc.can_redo());
        assert!(doc.redo());
        assert_eq!(doc.items(), &[mosaic, rect]);
    }

    #[test]
    fn text_cancel_and_commit() {
        let mut d = AnnotationDoc::new();
        let old = AnnotationItem {
            kind: AnnotationKind::Text {
                pos: PointF::new(10., 20.),
                text: "原文".into(),
                font_size: 18.,
            },
            color: ColorRgba::WHITE,
            stroke_width: 2.,
        };
        d.push(old.clone());
        for accept in [false, true] {
            assert!(d.select(PointI::new(15, 22)));
            assert!(d.edit_text());
            if let AnnotationKind::Text { text, .. } = &mut d.active_mut().unwrap().kind {
                text.push('字');
            }
            assert!(d.finish_edit(accept));
            assert_eq!(d.items()[0] != old, accept);
        }
        d.undo();
        assert_eq!(d.items()[0], old);
    }
}
