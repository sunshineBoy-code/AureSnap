//! High-performance vertical scroll image stitcher with sticky header/footer detection.

use crate::types::CapturedImage;

const COARSE_COLS: usize = 32;
const FINE_COLS: usize = 64;

/// Maximum per-channel MAD across sampled rows to consider two frames unchanged.
const UNCHANGED_AVG_MAD: f64 = 1.5;
/// Per-row MAD above which a row counts as visibly changed.
const ROW_CHANGED_MAD: f64 = 5.0;
/// Maximum fraction of changed rows allowed while still treating frames as unchanged.
const UNCHANGED_MAX_CHANGED_RATIO: f64 = 0.04;

/// Maximum per-channel MAD at the same y-offset to classify a row as sticky UI.
const STICKY_ROW_MAD: f64 = 3.0;
/// Maximum per-channel RGB MAD in the fine verification pass to accept an overlap shift.
const FINE_MATCH_MAX_MAD: f64 = 14.0;

/// Minimum vertical scroll delta (`dy`) searched during overlap matching.
const MIN_SEARCH_DY: u32 = 1;
/// Minimum average vertical luminance gradient considered non-flat texture.
const FLAT_GRADIENT_THRESHOLD: f64 = 1.0;
/// Penalty applied in coarse ranking to completely flat overlap regions so blank margins
/// do not evict true textured matches.
const FLAT_COARSE_PENALTY: f64 = 8.0;

/// Result of pushing a newly captured frame into [`ScrollStitcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchOutcome {
    FirstFrame,
    Appended { dy: u32, total_height: u32 },
    Unchanged,
    NoOverlap { total_height: u32 },
}

/// Incrementally stitches vertically scrolled frames into a single tall [`CapturedImage`].
pub struct ScrollStitcher {
    max_height: u32,
    origin_x: i32,
    origin_y: i32,
    width: u32,
    total_height: u32,
    canvas_bgra: Vec<u8>,
    prev_frame: Option<CapturedImage>,
    // Store viewports and replaced edge rows, never a copy of the whole canvas.
    undo: std::collections::VecDeque<(CapturedImage, Vec<u8>, u32)>,
    upward: bool,
    frame_count: usize,
}

impl Default for ScrollStitcher {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_HEIGHT)
    }
}

impl ScrollStitcher {
    pub const MAX_FRAMES: usize = 200;
    /// Default vertical height safety cap in pixels.
    pub const DEFAULT_MAX_HEIGHT: u32 = 65_535;

    /// Creates a new stitcher capped at `max_height` pixels (minimum 1).
    pub fn new(max_height: u32) -> Self {
        Self {
            max_height: max_height.max(1),
            origin_x: 0,
            origin_y: 0,
            width: 0,
            total_height: 0,
            canvas_bgra: Vec::new(),
            prev_frame: None,
            undo: Default::default(),
            upward: false,
            frame_count: 0,
        }
    }

    pub(super) fn upward(&self) -> bool {
        self.upward
    }

    pub(super) fn set_upward(&mut self, upward: bool) {
        if self.frame_count <= 1 {
            self.upward = upward;
        }
    }

    /// Pushes a new viewport frame and stitches any newly revealed vertical content.
    pub fn push_frame(&mut self, frame: CapturedImage) -> StitchOutcome {
        if self.frame_count >= Self::MAX_FRAMES {
            return StitchOutcome::Unchanged;
        }
        if !is_valid_image(&frame) {
            return StitchOutcome::Unchanged;
        }

        let Some(prev) = self.prev_frame.as_ref() else {
            let stride = frame.stride();
            // Bound the final canvas even for a wide virtual desktop.
            self.max_height = self
                .max_height
                .min(((256 * 1024 * 1024 / stride) as u32).max(frame.height));
            let take_rows = frame.height.min(self.max_height);
            let byte_len = stride.saturating_mul(take_rows as usize);

            self.origin_x = frame.origin_x;
            self.origin_y = frame.origin_y;
            self.width = frame.width;
            self.total_height = take_rows;
            self.canvas_bgra = frame.bgra[..byte_len].to_vec();
            self.prev_frame = Some(frame);
            self.frame_count = 1;
            return StitchOutcome::FirstFrame;
        };

        if frame.width != prev.width || frame.height != prev.height {
            return StitchOutcome::Unchanged;
        }

        let coarse_cols = sample_columns_fixed::<COARSE_COLS>(frame.width);
        let fine_cols = sample_columns_fixed::<FINE_COLS>(frame.width);

        if is_unchanged_frame(prev, &frame, &coarse_cols) {
            return StitchOutcome::Unchanged;
        }

        let (sticky_top, sticky_bottom) = detect_sticky_margins(prev, &frame, &coarse_cols);
        let h = frame.height;
        let content_end = h.saturating_sub(sticky_bottom);

        let shift = |up: bool| {
            let (a, b) = if up { (&frame, prev) } else { (prev, &frame) };
            find_best_shift(a, b, sticky_top, sticky_bottom, &coarse_cols, &fine_cols)
        };
        // Before locking the growing edge, check whether a near-repeat in the
        // preferred direction hides a better match in the opposite direction.
        let mut up = self.upward;
        let mut matched = shift(up);
        if self.frame_count == 1 && !matches!(matched, Some((_, 0.0))) {
            if let Some(other) = shift(!up) {
                if matched.is_none_or(|(_, error)| other.1 < error) {
                    up = !up;
                    matched = Some(other);
                }
            }
        }
        if let Some((dy, _)) = matched {
            self.upward = up;
            let remaining = self.max_height.saturating_sub(self.total_height);
            if remaining == 0 {
                return StitchOutcome::Unchanged;
            }

            let added_dy = dy.min(remaining);
            let stride = frame.stride();
            let edge_len = if up { sticky_top } else { sticky_bottom } as usize * stride;
            let edge = if up {
                &self.canvas_bgra[..edge_len]
            } else {
                &self.canvas_bgra[self.canvas_bgra.len() - edge_len..]
            };
            let cost = prev.bgra.len() + edge_len;
            let mut used = self
                .undo
                .iter()
                .map(|(frame, edge, _)| frame.bgra.len() + edge.len())
                .sum::<usize>();
            while self.undo.len() >= 20 || used + cost > 96 * 1024 * 1024 {
                let Some((frame, edge, _)) = self.undo.pop_front() else {
                    break;
                };
                used -= frame.bgra.len() + edge.len();
            }
            if let Some(old) = self.prev_frame.take() {
                self.undo.push_back((old, edge.to_vec(), self.total_height));
            }
            if up {
                let added = added_dy as usize * stride;
                let end = edge_len + dy as usize * stride;
                let old_len = self.canvas_bgra.len();
                self.canvas_bgra.resize(old_len + added, 0);
                self.canvas_bgra
                    .copy_within(edge_len..old_len, edge_len + added);
                self.canvas_bgra[..edge_len].copy_from_slice(&frame.bgra[..edge_len]);
                self.canvas_bgra[edge_len..edge_len + added]
                    .copy_from_slice(&frame.bgra[end - added..end]);
                self.total_height += added_dy;
            } else {
                self.append_with_footer(&frame, content_end - dy, added_dy, sticky_bottom);
            }
            self.prev_frame = Some(frame);
            self.frame_count += 1;
            return StitchOutcome::Appended {
                dy: added_dy,
                total_height: self.total_height,
            };
        }

        // Keep the last matched frame and canvas for manual realignment.
        StitchOutcome::NoOverlap {
            total_height: self.total_height,
        }
    }

    pub(super) fn pixels(&self) -> &[u8] {
        &self.canvas_bgra
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(super) fn undo_last(&mut self) -> bool {
        let Some((previous, edge, height)) = self.undo.pop_back() else {
            return false;
        };
        let size = previous.stride() * height as usize;
        if self.upward {
            let offset = self.canvas_bgra.len() - size;
            self.canvas_bgra.copy_within(offset.., 0);
            self.canvas_bgra.truncate(size);
            self.canvas_bgra[..edge.len()].copy_from_slice(&edge);
        } else {
            self.canvas_bgra.truncate(size - edge.len());
            self.canvas_bgra.extend(edge);
        }
        self.prev_frame = Some(previous);
        self.total_height = height;
        self.frame_count -= 1;
        true
    }

    pub fn at_height_limit(&self) -> bool {
        self.total_height >= self.max_height
    }

    /// Returns the number of stitched frames accumulated so far.
    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// Returns the current stitched `(width, height)` dimensions in pixels.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.total_height)
    }

    /// Consumes the stitcher and returns the stitched [`CapturedImage`], or `None` if empty.
    pub fn into_image(self) -> Option<CapturedImage> {
        if self.width == 0 || self.total_height == 0 || self.canvas_bgra.is_empty() {
            return None;
        }
        Some(CapturedImage {
            origin_x: self.origin_x,
            origin_y: self.origin_y,
            width: self.width,
            height: self.total_height,
            bgra: self.canvas_bgra,
        })
    }

    /// Replaces the trailing `sticky_bottom` footer rows in `canvas_bgra`, appends `add_rows`
    /// starting at `src_start_y`, and re-attaches `frame`'s sticky footer rows at the bottom.
    fn append_with_footer(
        &mut self,
        frame: &CapturedImage,
        src_start_y: u32,
        add_rows: u32,
        sticky_bottom: u32,
    ) {
        if add_rows == 0 {
            return;
        }

        let stride = frame.stride();
        let footer_rows = sticky_bottom.min(self.total_height).min(frame.height);
        let footer_bytes = stride.saturating_mul(footer_rows as usize);

        // Remove the previous frame's sticky footer from the tail of the stitched canvas.
        let base_len = self.canvas_bgra.len().saturating_sub(footer_bytes);
        self.canvas_bgra.truncate(base_len);

        // Append the newly revealed content rows.
        let src_end_y = src_start_y.saturating_add(add_rows).min(frame.height);
        let actual_added = src_end_y.saturating_sub(src_start_y);
        let content_byte_start = stride.saturating_mul(src_start_y as usize);
        let content_byte_end = stride.saturating_mul(src_end_y as usize);
        self.canvas_bgra
            .extend_from_slice(&frame.bgra[content_byte_start..content_byte_end]);

        // Re-append the current frame's sticky footer cleanly at the very bottom.
        if footer_rows > 0 {
            let footer_start_y = frame.height.saturating_sub(footer_rows);
            let f_start = stride.saturating_mul(footer_start_y as usize);
            let f_end = stride.saturating_mul(frame.height as usize);
            self.canvas_bgra
                .extend_from_slice(&frame.bgra[f_start..f_end]);
        }

        self.total_height = self.total_height.saturating_add(actual_added);
    }
}

fn is_valid_image(img: &CapturedImage) -> bool {
    if img.width == 0 || img.height == 0 {
        return false;
    }
    img.stride()
        .checked_mul(img.height as usize)
        .is_some_and(|expected| img.bgra.len() == expected)
}

/// Computes `N` evenly spaced horizontal sample columns, ignoring 16px left/right margins
/// (e.g. scrollbars and window borders) whenever the image is wider than 48px.
fn sample_columns_fixed<const N: usize>(width: u32) -> [usize; N] {
    let mut cols = [0usize; N];
    if width == 0 {
        return cols;
    }
    let (x_start, x_end) = if width > 48 {
        (16usize, (width as usize) - 16)
    } else {
        (0usize, width as usize)
    };
    let span = x_end.saturating_sub(x_start).max(1);
    if N <= 1 || span == 1 {
        cols.fill(x_start.min((width as usize) - 1));
        return cols;
    }
    for (i, slot) in cols.iter_mut().enumerate() {
        let offset = (i * (span - 1)) / (N - 1);
        *slot = (x_start + offset).min((width as usize) - 1);
    }
    cols
}

/// Computes normalized per-channel RGB mean absolute difference between row `y_a` of `a`
/// and row `y_b` of `b` across `cols`.
fn row_rgb_mad(a: &CapturedImage, y_a: u32, b: &CapturedImage, y_b: u32, cols: &[usize]) -> f64 {
    if cols.is_empty() {
        return 0.0;
    }
    let stride_a = a.stride();
    let stride_b = b.stride();
    let row_a_off = (y_a as usize) * stride_a;
    let row_b_off = (y_b as usize) * stride_b;
    let buf_a = &a.bgra;
    let buf_b = &b.bgra;

    let mut diff_sum: u64 = 0;
    for &x in cols {
        let ia = row_a_off + x * 4;
        let ib = row_b_off + x * 4;
        diff_sum += (buf_a[ia] as i32 - buf_b[ib] as i32).unsigned_abs() as u64;
        diff_sum += (buf_a[ia + 1] as i32 - buf_b[ib + 1] as i32).unsigned_abs() as u64;
        diff_sum += (buf_a[ia + 2] as i32 - buf_b[ib + 2] as i32).unsigned_abs() as u64;
    }
    diff_sum as f64 / (cols.len() * 3) as f64
}

/// Fast sampled check to detect exact duplicates or stationary frames (tolerating minor caret blink).
fn is_unchanged_frame(
    prev: &CapturedImage,
    curr: &CapturedImage,
    cols: &[usize; COARSE_COLS],
) -> bool {
    let h = prev.height;
    if h == 0 {
        return true;
    }
    let sample_rows = (h as usize).min(64);
    let mut total_mad = 0.0f64;
    let mut changed_rows = 0usize;

    for i in 0..sample_rows {
        let y = if sample_rows <= 1 {
            0
        } else {
            ((i * ((h as usize) - 1)) / (sample_rows - 1)) as u32
        };
        let mad = row_rgb_mad(prev, y, curr, y, cols);
        total_mad += mad;
        if mad > ROW_CHANGED_MAD {
            changed_rows += 1;
        }
    }

    let avg_mad = total_mad / sample_rows as f64;
    let changed_ratio = changed_rows as f64 / sample_rows as f64;
    avg_mad < UNCHANGED_AVG_MAD && changed_ratio < UNCHANGED_MAX_CHANGED_RATIO
}

/// Detects fixed/sticky top header and bottom footer row counts by finding contiguous rows
/// at the top and bottom edges that remain nearly identical at the same y-offset.
fn detect_sticky_margins(
    prev: &CapturedImage,
    curr: &CapturedImage,
    cols: &[usize; COARSE_COLS],
) -> (u32, u32) {
    let h = prev.height;
    let max_top = (h / 3).min(180);
    let max_bottom = (h / 4).min(140);

    let mut sticky_top = 0u32;
    while sticky_top < max_top {
        if row_rgb_mad(prev, sticky_top, curr, sticky_top, cols) < STICKY_ROW_MAD {
            sticky_top += 1;
        } else {
            break;
        }
    }

    let mut sticky_bottom = 0u32;
    while sticky_bottom < max_bottom {
        let y = h - 1 - sticky_bottom;
        if y <= sticky_top {
            break;
        }
        if row_rgb_mad(prev, y, curr, y, cols) < STICKY_ROW_MAD {
            sticky_bottom += 1;
        } else {
            break;
        }
    }

    (sticky_top, sticky_bottom)
}

/// Computes per-row horizontal luminance signatures across `COARSE_COLS` columns for `start_y..end_y`.
fn compute_row_signatures(
    img: &CapturedImage,
    start_y: u32,
    end_y: u32,
    cols: &[usize; COARSE_COLS],
) -> Vec<[u8; COARSE_COLS]> {
    let count = end_y.saturating_sub(start_y) as usize;
    let stride = img.stride();
    let buf = &img.bgra;
    let mut sigs = Vec::with_capacity(count);

    for y in start_y..end_y {
        let row_off = (y as usize) * stride;
        let mut row_sig = [0u8; COARSE_COLS];
        for (dst, &x) in row_sig.iter_mut().zip(cols.iter()) {
            let idx = row_off + x * 4;
            let b = buf[idx] as u32;
            let g = buf[idx + 1] as u32;
            let r = buf[idx + 2] as u32;
            *dst = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
        sigs.push(row_sig);
    }

    sigs
}

#[derive(Debug, Clone, Copy)]
struct CoarseCandidate {
    dy: u32,
    score: f64,
}

/// Coarse-to-fine vertical shift estimator.
///
/// Searches `dy` in `1 ..= (content_h * 90 / 100)` where `prev[sticky_top + dy .. content_end]`
/// aligns with `curr[sticky_top .. content_end - dy]`, ranks the top 3 coarse candidates, and
/// verifies them with 64-column full RGB pixel comparisons.
fn find_best_shift(
    prev: &CapturedImage,
    curr: &CapturedImage,
    sticky_top: u32,
    sticky_bottom: u32,
    coarse_cols: &[usize; COARSE_COLS],
    fine_cols: &[usize; FINE_COLS],
) -> Option<(u32, f64)> {
    let h = prev.height;
    let content_end = h.saturating_sub(sticky_bottom);
    let content_h = content_end.saturating_sub(sticky_top);

    let max_dy = (content_h * 90 / 100).min(content_h.saturating_sub(4));
    if max_dy < MIN_SEARCH_DY {
        return None;
    }

    let prev_sig = compute_row_signatures(prev, sticky_top, content_end, coarse_cols);
    let curr_sig = compute_row_signatures(curr, sticky_top, content_end, coarse_cols);

    // Precompute vertical luminance gradient per row in `curr_sig` to detect flat bands.
    let mut curr_vgrad = vec![0u32; curr_sig.len()];
    for r in 1..curr_sig.len() {
        let mut gsum = 0u32;
        for c in 0..COARSE_COLS {
            gsum += (curr_sig[r][c] as i32 - curr_sig[r - 1][c] as i32).unsigned_abs();
        }
        curr_vgrad[r] = gsum;
    }
    let mut vgrad_prefix = vec![0u64; curr_sig.len() + 1];
    for r in 0..curr_sig.len() {
        vgrad_prefix[r + 1] = vgrad_prefix[r] + curr_vgrad[r] as u64;
    }

    let mut top3: Vec<CoarseCandidate> = Vec::with_capacity(4);

    for dy in MIN_SEARCH_DY..=max_dy {
        let ov = (content_h - dy) as usize;
        let row_step = (ov / 128).max(1);
        let mut diff_sum: u64 = 0;
        let mut sampled_rows: usize = 0;

        let mut r = 0usize;
        while r < ov {
            let ps = &prev_sig[dy as usize + r];
            let cs = &curr_sig[r];
            for c in 0..COARSE_COLS {
                diff_sum += (ps[c] as i32 - cs[c] as i32).unsigned_abs() as u64;
            }
            sampled_rows += 1;
            r += row_step;
        }

        if sampled_rows == 0 {
            continue;
        }

        let coarse_mad = diff_sum as f64 / (sampled_rows * COARSE_COLS) as f64;
        let avg_vgrad = if ov > 1 {
            (vgrad_prefix[ov] - vgrad_prefix[1]) as f64 / ((ov - 1) * COARSE_COLS) as f64
        } else {
            0.0
        };
        let penalty = if avg_vgrad < FLAT_GRADIENT_THRESHOLD {
            FLAT_COARSE_PENALTY
        } else {
            0.0
        };
        let score = coarse_mad + penalty;

        // Keep the top 3 candidates with the lowest score (tie-breaking by smaller dy = larger overlap).
        let insert_pos = top3.iter().position(|c| {
            score < c.score - 1e-6 || ((score - c.score).abs() <= 1e-6 && dy < c.dy)
        });
        if let Some(pos) = insert_pos {
            top3.insert(pos, CoarseCandidate { dy, score });
            if top3.len() > 3 {
                top3.truncate(3);
            }
        } else if top3.len() < 3 {
            top3.push(CoarseCandidate { dy, score });
        }
    }

    // Fine 64-column full-RGB verification across the top 3 coarse candidates.
    let mut best: Option<(u32, f64, bool)> = None;

    for cand in top3 {
        let dy = cand.dy;
        let ov = (content_h - dy) as usize;
        let fine_step = (ov / 160).max(1);
        let mut fine_sum = 0.0f64;
        let mut fine_rows = 0usize;

        let mut r = 0usize;
        while r < ov {
            let y_prev = sticky_top + dy + r as u32;
            let y_curr = sticky_top + r as u32;
            fine_sum += row_rgb_mad(prev, y_prev, curr, y_curr, fine_cols);
            fine_rows += 1;
            r += fine_step;
        }

        if fine_rows == 0 {
            continue;
        }

        let fine_mad = fine_sum / fine_rows as f64;
        if fine_mad >= FINE_MATCH_MAX_MAD {
            continue;
        }

        let avg_vgrad = if ov > 1 {
            (vgrad_prefix[ov] - vgrad_prefix[1]) as f64 / ((ov - 1) * COARSE_COLS) as f64
        } else {
            0.0
        };
        let is_textured = avg_vgrad >= FLAT_GRADIENT_THRESHOLD;

        // Reject tiny completely flat overlaps (e.g. blank white margin matching blank margin).
        if !is_textured && ov < (content_h as usize / 2).max(24) {
            continue;
        }

        let replace = match best {
            None => true,
            Some((best_dy, best_mad, best_textured)) => {
                if is_textured != best_textured {
                    is_textured
                } else if (fine_mad - best_mad).abs() < 0.5 {
                    dy < best_dy
                } else {
                    fine_mad < best_mad
                }
            }
        };

        if replace {
            best = Some((dy, fine_mad, is_textured));
        }
    }

    best.map(|(dy, error, _)| (dy, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generates a deterministic richly textured synthetic document of size `(width, height)`.
    fn make_textured_doc(width: u32, height: u32, seed: u32) -> Vec<u8> {
        let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            let band = (y / 14) + seed;
            let row_hash = y
                .wrapping_mul(2_654_435_761)
                .wrapping_add(seed.wrapping_mul(101));
            for x in 0..width {
                let col_hash = x.wrapping_mul(2_246_822_519);
                let mix = row_hash ^ col_hash ^ (band.wrapping_mul(374_761_393));
                let is_text_bar = (y % 14) >= 4
                    && (y % 14) <= 9
                    && (x >= 20 && x + 20 < width)
                    && !((x / 9) ^ (y / 7) ^ seed).is_multiple_of(3);

                let (r, g, b) = if is_text_bar {
                    (
                        (30 + (mix & 0x7F)) as u8,
                        (40 + ((mix >> 8) & 0x7F)) as u8,
                        (60 + ((mix >> 16) & 0x7F)) as u8,
                    )
                } else {
                    (
                        (180 + ((y.wrapping_mul(5) + x / 3) % 70)) as u8,
                        (190 + ((y.wrapping_mul(3) + band * 7) % 60)) as u8,
                        (200 + ((y.wrapping_mul(7) + x / 5) % 50)) as u8,
                    )
                };
                bgra.push(b);
                bgra.push(g);
                bgra.push(r);
                bgra.push(255);
            }
        }
        bgra
    }

    fn slice_frame(
        doc: &[u8],
        width: u32,
        y_offset: u32,
        viewport_h: u32,
        origin_x: i32,
        origin_y: i32,
    ) -> CapturedImage {
        let stride = (width as usize) * 4;
        let start = (y_offset as usize) * stride;
        let end = ((y_offset + viewport_h) as usize) * stride;
        CapturedImage {
            origin_x,
            origin_y,
            width,
            height: viewport_h,
            bgra: doc[start..end].to_vec(),
        }
    }

    fn make_solid_bar(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            for x in 0..width {
                // Add subtle static UI chrome detail inside the sticky bar.
                let accent = if y == height - 1 { 30 } else if x % 24 < 6 { 12 } else { 0 };
                bgra.push(b.saturating_add(accent));
                bgra.push(g.saturating_add(accent));
                bgra.push(r.saturating_add(accent));
                bgra.push(255);
            }
        }
        bgra
    }

    #[test]
    fn hard_frame_limit_rejects_another_append() {
        let mut stitcher = ScrollStitcher::default();
        let doc = make_textured_doc(240, 500, 1);
        stitcher.push_frame(slice_frame(&doc, 240, 0, 220, 0, 0));
        stitcher.frame_count = ScrollStitcher::MAX_FRAMES;
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, 240, 60, 220, 0, 0)),
            StitchOutcome::Unchanged
        );
        assert_eq!(stitcher.dimensions(), (240, 220));
    }

    #[test]
    fn stitches_four_textured_frames_with_exact_height_and_pixels() {
        let width = 240;
        let viewport_h = 220;
        let doc = make_textured_doc(width, 500, 1);

        let mut stitcher = ScrollStitcher::new(ScrollStitcher::DEFAULT_MAX_HEIGHT);
        assert_eq!(stitcher.frame_count(), 0);
        assert_eq!(stitcher.dimensions(), (0, 0));

        // Frame 0: y = 0..220
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 0, viewport_h, 100, 200)),
            StitchOutcome::FirstFrame
        );
        // Frame 1: scrolled by 60px -> y = 60..280
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 60, viewport_h, 100, 200)),
            StitchOutcome::Appended {
                dy: 60,
                total_height: 280,
            }
        );
        // Frame 2: scrolled by 85px -> y = 145..365
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 145, viewport_h, 100, 200)),
            StitchOutcome::Appended {
                dy: 85,
                total_height: 365,
            }
        );
        // Frame 3: scrolled by 40px -> y = 185..405
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 185, viewport_h, 100, 200)),
            StitchOutcome::Appended {
                dy: 40,
                total_height: 405,
            }
        );

        assert_eq!(stitcher.frame_count(), 4);
        assert_eq!(stitcher.dimensions(), (width, 405));

        let stitched = stitcher.into_image().expect("stitched image");
        assert_eq!(stitched.origin_x, 100);
        assert_eq!(stitched.origin_y, 200);
        assert_eq!(stitched.width, width);
        assert_eq!(stitched.height, 405);

        let expected_bytes = (width as usize) * 405 * 4;
        assert_eq!(stitched.bgra, doc[..expected_bytes]);
    }

    #[test]
    fn stitches_page_with_sticky_header_and_sticky_footer_without_duplication() {
        let width = 260;
        let header_h = 40;
        let footer_h = 24;
        let content_view_h = 180;
        let viewport_h = header_h + content_view_h + footer_h; // 244

        let header = make_solid_bar(width, header_h, 20, 35, 60);
        let footer = make_solid_bar(width, footer_h, 30, 45, 55);
        let content_doc = make_textured_doc(width, 500, 7);
        let stride = (width as usize) * 4;

        let build_frame = |scroll_y: u32| -> CapturedImage {
            let mut bgra = Vec::with_capacity((viewport_h as usize) * stride);
            bgra.extend_from_slice(&header);
            let c_start = (scroll_y as usize) * stride;
            let c_end = ((scroll_y + content_view_h) as usize) * stride;
            bgra.extend_from_slice(&content_doc[c_start..c_end]);
            bgra.extend_from_slice(&footer);
            CapturedImage {
                origin_x: 10,
                origin_y: 20,
                width,
                height: viewport_h,
                bgra,
            }
        };

        let mut up = ScrollStitcher::default();
        for y in [165, 125, 50, 0] {
            up.push_frame(build_frame(y));
        }
        let mut stitcher = ScrollStitcher::new(16_384);
        assert_eq!(stitcher.push_frame(build_frame(0)), StitchOutcome::FirstFrame);
        assert_eq!(
            stitcher.push_frame(build_frame(50)),
            StitchOutcome::Appended {
                dy: 50,
                total_height: viewport_h + 50,
            }
        );
        assert_eq!(
            stitcher.push_frame(build_frame(125)),
            StitchOutcome::Appended {
                dy: 75,
                total_height: viewport_h + 125,
            }
        );
        assert_eq!(
            stitcher.push_frame(build_frame(165)),
            StitchOutcome::Appended {
                dy: 40,
                total_height: viewport_h + 165,
            }
        );

        assert!(stitcher.undo_last());
        assert_eq!(stitcher.dimensions(), (width,viewport_h+125));
        assert!(matches!(stitcher.push_frame(build_frame(165)),StitchOutcome::Appended{dy:40,..}));
        assert_eq!(up.pixels(),stitcher.pixels());
        let expected_total_h = header_h + content_view_h + 165 + footer_h;
        let stitched = stitcher.into_image().expect("stitched sticky image");
        assert_eq!(stitched.height, expected_total_h);

        // Verify sticky header appears once at the very top.
        let header_bytes = (header_h as usize) * stride;
        assert_eq!(&stitched.bgra[..header_bytes], &header[..]);

        // Verify middle content is completely continuous with no duplicated header or footer.
        let content_rows = (content_view_h + 165) as usize;
        let content_bytes = content_rows * stride;
        assert_eq!(
            &stitched.bgra[header_bytes..header_bytes + content_bytes],
            &content_doc[..content_bytes]
        );

        // Verify sticky footer appears cleanly at the very bottom.
        let footer_bytes = (footer_h as usize) * stride;
        assert_eq!(
            &stitched.bgra[header_bytes + content_bytes..header_bytes + content_bytes + footer_bytes],
            &footer[..]
        );
    }

    #[test]
    fn identical_frame_returns_unchanged() {
        let width = 200;
        let viewport_h = 180;
        let doc = make_textured_doc(width, 300, 3);
        let f0 = slice_frame(&doc, width, 0, viewport_h, 0, 0);

        let mut stitcher = ScrollStitcher::new(16_384);
        assert_eq!(stitcher.push_frame(f0.clone()), StitchOutcome::FirstFrame);
        assert_eq!(stitcher.push_frame(f0), StitchOutcome::Unchanged);
        assert_eq!(stitcher.frame_count(), 1);
        assert_eq!(stitcher.dimensions(), (width, viewport_h));
    }

    #[test]
    fn max_height_cap_does_not_overflow_or_panic() {
        let width = 180;
        let viewport_h = 160;
        let doc = make_textured_doc(width, 600, 11);

        let mut stitcher = ScrollStitcher::new(250);
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 0, viewport_h, 0, 0)),
            StitchOutcome::FirstFrame
        );
        // 160 + 60 = 220 <= 250
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 60, viewport_h, 0, 0)),
            StitchOutcome::Appended {
                dy: 60,
                total_height: 220,
            }
        );
        assert!(!stitcher.at_height_limit());
        // 220 + 60 = 280 -> capped at 250 (dy clamped to 30)
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 120, viewport_h, 0, 0)),
            StitchOutcome::Appended {
                dy: 30,
                total_height: 250,
            }
        );
        assert!(stitcher.at_height_limit());
        // Already at cap -> does not overflow or panic
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc, width, 180, viewport_h, 0, 0)),
            StitchOutcome::Unchanged
        );

        let img = stitcher.into_image().expect("capped image");
        assert_eq!(img.height, 250);
        assert_eq!(img.bgra.len(), (width as usize) * 250 * 4);
    }

    #[test]
    fn small_manual_steps_survive_idle_missed_overlap_and_undo() {
        let doc = make_textured_doc(96, 300, 44);
        let frame = |y| slice_frame(&doc, 96, y, 48, 0, 0);
        let mut s = ScrollStitcher::default();
        s.push_frame(frame(0));
        for _ in 0..6 {
            assert_eq!(s.push_frame(frame(0)), StitchOutcome::Unchanged);
        }
        assert!(matches!(s.push_frame(frame(3)), StitchOutcome::Appended { dy: 3, .. }));
        assert!(matches!(s.push_frame(frame(150)), StitchOutcome::NoOverlap { .. }));
        let saved = s.pixels().to_vec();
        assert!(matches!(s.push_frame(frame(20)), StitchOutcome::Appended { dy: 17, .. }));
        assert!(s.undo_last());
        assert_eq!(s.pixels(), saved);
        assert_eq!(s.dimensions(), (96, 51));
        assert!(s.undo_last());
        assert_eq!(s.pixels(), frame(0).bgra);
        assert!(!s.undo_last());
        s.push_frame(frame(3));
        assert!(matches!(s.push_frame(frame(12)), StitchOutcome::Appended { dy: 9, .. }));
        assert_eq!(s.pixels(), slice_frame(&doc,96,0,60,0,0).bgra);
    }

    #[test]
    fn undo_depth_is_bounded_and_height_can_exceed_legacy_limit() {
        let doc = make_textured_doc(96, 19000, 1);
        let mut s = ScrollStitcher::default();
        for i in 0..26 {
            s.push_frame(slice_frame(&doc, 96, i * 700, 1200, 0, 0));
        }
        assert_eq!(s.dimensions(), (96, 18700));
        assert_eq!(s.pixels(), slice_frame(&doc, 96, 0, 18700, 0, 0).bgra);
        for _ in 0..20 {
            assert!(s.undo_last());
        }
        assert!(!s.undo_last());
        assert_eq!(s.dimensions(), (96, 4700));
    }

    #[test]
    fn near_repeating_rows_do_not_lock_the_wrong_scroll_direction() {
        // The opposite direction has a plausible 96px shift, but 24px is exact.
        // Replay both desktop selection sizes without opening a visible window.
        for (width, height) in [(180, 80), (1896, 1008)] {
            let mut doc = Vec::with_capacity((width * (height + 48) * 4) as usize);
            for y in 8u32..8 + height + 48 {
                let [r, g, b, _] = y.wrapping_mul(2654435761).to_le_bytes();
                for _ in 0..width {
                    doc.extend_from_slice(&[b, g, r, 255]);
                }
            }
            for up in [true, false] {
                let mut s = ScrollStitcher::default();
                s.set_upward(!up);
                let frame = |y| slice_frame(&doc, width, y, height, 0, 0);
                let first = if up { 48 } else { 0 };
                assert_eq!(s.push_frame(frame(first)), StitchOutcome::FirstFrame);
                assert_eq!(s.push_frame(frame(first)), StitchOutcome::Unchanged);
                for (offset, added) in [(24, 24), (48 - first, 48)] {
                    assert_eq!(
                        s.push_frame(frame(offset)),
                        StitchOutcome::Appended { dy: 24, total_height: height + added }
                    );
                    assert_eq!(s.upward(), up);
                    assert_eq!(s.push_frame(frame(offset)), StitchOutcome::Unchanged);
                }
                assert_eq!(s.frame_count(), 3);
                assert!(s.pixels() == doc, "{width}x{height}, up={up}");
            }
        }
    }

    #[test]
    fn upward_and_repeated_undo_preserve_exact_rows() {
        let doc = make_textured_doc(180, 500, 8);
        let frame = |y| slice_frame(&doc, 180, y, 120, 0, 0);
        let mut s = ScrollStitcher::default();
        for y in [180, 130, 80, 30] {
            s.push_frame(frame(y));
        }
        assert!(s.upward());
        for y in [30, 80, 130] {
            assert_eq!(s.pixels(), slice_frame(&doc, 180, y, 300 - y, 0, 0).bgra);
            assert!(s.undo_last());
        }
        assert_eq!(s.pixels(), frame(180).bgra);
        assert!(!s.undo_last());
        s.set_upward(false);
        s.push_frame(frame(230));
        assert_eq!(s.pixels(), slice_frame(&doc, 180, 180, 170, 0, 0).bgra);
    }

    #[test]
    fn no_overlap_preserves_canvas_and_previous_frame() {
        let empty = ScrollStitcher::new(1000);
        assert!(empty.into_image().is_none());

        let width = 200;
        let viewport_h = 150;
        let doc_a = make_textured_doc(width, 200, 1);
        let doc_b = make_textured_doc(width, 200, 999);

        let mut stitcher = ScrollStitcher::new(240);
        assert_eq!(
            stitcher.push_frame(slice_frame(&doc_a, width, 0, viewport_h, 0, 0)),
            StitchOutcome::FirstFrame
        );
        let outcome = stitcher.push_frame(slice_frame(&doc_b, width, 0, viewport_h, 0, 0));
        assert_eq!(outcome, StitchOutcome::NoOverlap { total_height: 150 });

        let img = stitcher.into_image().expect("stitched no-overlap image");
        assert_eq!(img.height, viewport_h);
        assert_eq!(img.bgra, slice_frame(&doc_a, width, 0, viewport_h, 0, 0).bgra);
    }
}
