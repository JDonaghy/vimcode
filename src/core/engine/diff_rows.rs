//! Aligned-row scrolling for diff panes.
//!
//! A diff pane paints screen rows for every entry of its aligned sequence that
//! survives folding: every source line outside a closed fold, plus the filler
//! rows standing above such a line and the filler rows after the last source
//! line (padding opposite a tail the other file has).
//! With `'wrap'` on, an entry spans as many screen rows as the taller of the
//! two panes' wrapped lines, the pane with fewer segments padding the
//! difference with filler. Scrolling and cursor visibility are measured in
//! those screen rows, so a block of filler rows or a wrapped line scrolls row
//! by row and counts toward the viewport height. All positions below are
//! indices into the painted-row list, which holds an entry's aligned index
//! once per screen row it spans.
//!
//! The viewport never scrolls past the first screen row of the shorter pane's
//! last real line, so no pane ever paints only filler; the longer pane's tail
//! still scrolls into view opposite blank filler below that line.

use super::*;
use std::sync::Arc;

/// Inputs the wrapped height of every entry depends on: `'linebreak'`, both
/// panes' wrap widths and their text revisions.
type HeightsKey = (bool, usize, usize, Option<DiffPaneSignature>);

/// Marks a source line absent from an aligned sequence in a [`LineRows`] index.
const NO_ROW: usize = usize::MAX;

/// A window's source-line-to-aligned-row index and the aligned data
/// (revision, length) it was built from.
pub(crate) struct LineRows {
    tag: (u64, usize),
    rows: Arc<Vec<usize>>,
}

/// A cached painted-row list and the inputs it was built from.
pub(crate) struct PaintedRows {
    key: (u64, bool, Option<HeightsKey>),
    /// The window's closed folds in the order the view holds them.
    folds: Vec<(usize, usize)>,
    rows: Option<Arc<Vec<usize>>>,
    heights: Option<Arc<Vec<u16>>>,
    /// Aligned row of the last real source line the window paints.
    last_real: Option<usize>,
}

impl Engine {
    /// Aligned-sequence indices of the screen rows `window_id` paints, in
    /// order (an entry once per row it spans), or `None` when the window has
    /// no aligned-diff data or paints nothing. The list is reused until the
    /// aligned data, the window's folds, the hide-unchanged setting or the
    /// wrap inputs change.
    pub(crate) fn diff_painted_rows(&self, window_id: WindowId) -> Option<Arc<Vec<usize>>> {
        self.diff_painted(window_id).and_then(|c| c.0)
    }

    /// Screen rows each entry of `window_id`'s aligned sequence spans, or
    /// `None` when every entry is one row (`'wrap'` off, or nothing wraps).
    pub(crate) fn diff_row_heights(&self, window_id: WindowId) -> Option<Arc<Vec<u16>>> {
        self.diff_painted(window_id).and_then(|c| c.1)
    }

    #[allow(clippy::type_complexity)]
    fn diff_painted(
        &self,
        window_id: WindowId,
    ) -> Option<(Option<Arc<Vec<usize>>>, Option<Arc<Vec<u16>>>)> {
        let aligned = self.diff_aligned.get(&window_id)?;
        if aligned.is_empty() {
            return None;
        }
        let view = &self.windows.get(&window_id)?.view;
        let heights_key = self.diff_heights_key(window_id);
        let key = (
            self.diff_aligned_rev,
            self.diff_unchanged_hidden,
            heights_key,
        );
        let mut reusable_heights = None;
        if let Some(c) = self.diff_painted_rows_cache.borrow().get(&window_id) {
            let same_folds = c
                .folds
                .iter()
                .copied()
                .eq(view.folds.iter().map(|f| (f.start, f.end)));
            if c.key == key && same_folds {
                return Some((c.rows.clone(), c.heights.clone()));
            }
            if c.key.0 == key.0 && c.key.2 == key.2 {
                reusable_heights = Some(c.heights.clone());
            }
        }
        self.diff_painted_row_rebuilds
            .set(self.diff_painted_row_rebuilds.get() + 1);
        let raw_folds: Vec<(usize, usize)> = view.folds.iter().map(|f| (f.start, f.end)).collect();
        let mut folds = raw_folds.clone();
        folds.sort_unstable();
        let heights = match (reusable_heights, heights_key) {
            (Some(h), _) => h,
            (None, Some(k)) => self.build_diff_row_heights(k),
            (None, None) => None,
        };
        let rows =
            Self::build_diff_painted_rows(aligned, &folds, heights.as_ref().map(|h| h.as_slice()));
        let last_real = rows.as_ref().and_then(|r| {
            r.iter()
                .rev()
                .find(|&&i| aligned[i].source_line.is_some())
                .copied()
        });
        let mut cache = self.diff_painted_rows_cache.borrow_mut();
        cache.retain(|id, _| self.windows.contains_key(id));
        cache.insert(
            window_id,
            PaintedRows {
                key,
                folds: raw_folds,
                rows: rows.clone(),
                heights: heights.clone(),
                last_real,
            },
        );
        Some((rows, heights))
    }

    /// Aligned row of the last real source line `window_id` paints.
    fn diff_last_real_row(&self, window_id: WindowId) -> Option<usize> {
        self.diff_painted_rows(window_id)?;
        self.diff_painted_rows_cache
            .borrow()
            .get(&window_id)
            .and_then(|c| c.last_real)
    }

    /// Largest position, among `rows`, a viewport of `window_id` may start
    /// at: the first screen row of the earliest last real line of the window
    /// and of the windows it is scroll-bound to, so each of those panes still
    /// paints a real line.
    fn diff_max_top_position(&self, window_id: WindowId, rows: &[usize]) -> usize {
        let mut limit = self.diff_last_real_row(window_id);
        for &(a, b) in &self.scroll_bind_pairs {
            let partner = if a == window_id {
                b
            } else if b == window_id {
                a
            } else {
                continue;
            };
            if let Some(row) = self.diff_last_real_row(partner) {
                limit = Some(limit.map_or(row, |l| l.min(row)));
            }
        }
        let Some(limit) = limit else {
            return rows.len().saturating_sub(1);
        };
        rows.partition_point(|&r| r < limit)
            .min(rows.len().saturating_sub(1))
    }

    /// Largest top position that keeps `window_id`'s cursor painted even
    /// when it sits in a tail longer than the viewport, otherwise
    /// `diff_max_top_position`.
    fn diff_top_limit(&self, window_id: WindowId, rows: &[usize]) -> usize {
        let max_top = self.diff_max_top_position(window_id, rows);
        match self.diff_cursor_focus(window_id, rows) {
            Some((first, last)) => {
                let reach = (last + 1).saturating_sub(self.diff_viewport_rows(window_id));
                max_top.max(reach.min(first))
            }
            None => max_top,
        }
    }

    /// Positions, among `rows`, of the first and last screen row that must be
    /// painted for `window_id`'s cursor: all of its line when the line fits
    /// the viewport, otherwise just the row holding the cursor column.
    fn diff_cursor_focus(&self, window_id: WindowId, rows: &[usize]) -> Option<(usize, usize)> {
        let (first, last, cur) = self.diff_cursor_span(window_id, rows)?;
        if last + 1 - first <= self.diff_viewport_rows(window_id) {
            Some((first, last))
        } else {
            Some((cur, cur))
        }
    }

    /// Wrap width `window_id` paints at: the width its last paint measured,
    /// else its viewport estimate.
    fn diff_wrap_cols(&self, window_id: WindowId) -> usize {
        self.paint_viewport_cols
            .borrow()
            .get(&window_id)
            .copied()
            .filter(|&c| c > 0)
            .or_else(|| self.windows.get(&window_id).map(|w| w.view.viewport_cols))
            .unwrap_or(0)
    }

    /// Key of the wrap inputs shared by `window_id`'s diff pair, `None` when
    /// rows are not wrapped.
    fn diff_heights_key(&self, window_id: WindowId) -> Option<HeightsKey> {
        if !self.settings.wrap {
            return None;
        }
        let (a, b) = self.diff_window_pair?;
        if window_id != a && window_id != b {
            return None;
        }
        let (cols_a, cols_b) = (self.diff_wrap_cols(a), self.diff_wrap_cols(b));
        if cols_a == 0 || cols_b == 0 {
            return None;
        }
        Some((
            self.settings.linebreak,
            cols_a,
            cols_b,
            self.diff_pane_signature(a, b),
        ))
    }

    /// Screen rows `line` of `window_id` paints at wrap width `cols`: one
    /// entry per wrap segment the renderer emits.
    fn diff_line_rows(
        &self,
        window_id: WindowId,
        line: usize,
        cols: usize,
        linebreak: bool,
    ) -> usize {
        let Some(w) = self.windows.get(&window_id) else {
            return 1;
        };
        let Some(bs) = self.buffer_manager.get(w.buffer_id) else {
            return 1;
        };
        let content = &bs.buffer.content;
        if line >= content.len_lines() {
            return 1;
        }
        let text = content.line(line);
        // The EOL does not count toward a line's width, so a line that
        // fits including it certainly fits without it.
        if text.len_chars() <= cols {
            return 1;
        }
        let text = text.to_string();
        engine_visual_rows_for_line(text.trim_end_matches(['\n', '\r']), cols, linebreak)
    }

    /// Height of every aligned entry: the taller of the two panes' wrapped
    /// lines (filler counts as no rows), at least one.
    fn build_diff_row_heights(&self, key: HeightsKey) -> Option<Arc<Vec<u16>>> {
        let (linebreak, cols_a, cols_b, _) = key;
        let (a, b) = self.diff_window_pair?;
        let (al_a, al_b) = (self.diff_aligned.get(&a)?, self.diff_aligned.get(&b)?);
        let side = |win: WindowId, entry: Option<&AlignedDiffEntry>, cols: usize| {
            entry
                .and_then(|e| e.source_line)
                .map_or(1, |l| self.diff_line_rows(win, l, cols, linebreak))
        };
        let heights: Vec<u16> = (0..al_a.len().max(al_b.len()))
            .map(|i| {
                let rows = side(a, al_a.get(i), cols_a).max(side(b, al_b.get(i), cols_b));
                rows.clamp(1, u16::MAX as usize) as u16
            })
            .collect();
        heights.iter().any(|&h| h > 1).then(|| Arc::new(heights))
    }

    /// Painted rows for `aligned` given its window's sorted closed `folds`
    /// and per-entry `heights`.
    fn build_diff_painted_rows(
        aligned: &[AlignedDiffEntry],
        folds: &[(usize, usize)],
        heights: Option<&[u16]>,
    ) -> Option<Arc<Vec<usize>>> {
        let (mut next_fold, mut max_end) = (0usize, None::<usize>);
        let mut rows = Vec::with_capacity(aligned.len());
        let push = |rows: &mut Vec<usize>, i: usize| {
            let n = heights.and_then(|h| h.get(i)).map_or(1, |&h| h as usize);
            rows.extend(std::iter::repeat_n(i, n));
        };
        let mut filler_start: Option<usize> = None;
        for (i, entry) in aligned.iter().enumerate() {
            let Some(line) = entry.source_line else {
                filler_start.get_or_insert(i);
                continue;
            };
            while next_fold < folds.len() && folds[next_fold].0 < line {
                max_end = max_end.max(Some(folds[next_fold].1));
                next_fold += 1;
            }
            let hidden = max_end.is_some_and(|end| end >= line);
            if !hidden {
                if let Some(start) = filler_start {
                    (start..i).for_each(|j| push(&mut rows, j));
                }
                push(&mut rows, i);
            }
            filler_start = None;
        }
        // Filler after the last source line is always painted.
        if let Some(start) = filler_start {
            (start..aligned.len()).for_each(|j| push(&mut rows, j));
        }
        (!rows.is_empty()).then(|| Arc::new(rows))
    }

    /// Aligned row holding source `line` of `window_id`.
    pub(crate) fn diff_row_of_line(&self, window_id: WindowId, line: usize) -> Option<usize> {
        let index = self.diff_line_index(window_id)?;
        index.get(line).copied().filter(|&row| row != NO_ROW)
    }

    /// First aligned row of `window_id` whose source line is at or after
    /// `line`.
    pub(crate) fn diff_row_at_or_after_line(
        &self,
        window_id: WindowId,
        line: usize,
    ) -> Option<usize> {
        let index = self.diff_line_index(window_id)?;
        index
            .get(line..)?
            .iter()
            .copied()
            .find(|&row| row != NO_ROW)
    }

    /// Aligned row of each source line of `window_id` (`NO_ROW` for a line the
    /// sequence does not hold). Built once per aligned sequence.
    fn diff_line_index(&self, window_id: WindowId) -> Option<Arc<Vec<usize>>> {
        let aligned = self.diff_aligned.get(&window_id)?;
        let tag = (self.diff_aligned_rev, aligned.len());
        if let Some(c) = self.diff_line_rows_cache.borrow().get(&window_id) {
            if c.tag == tag {
                return Some(c.rows.clone());
            }
        }
        self.diff_aligned_scan_steps
            .set(self.diff_aligned_scan_steps.get() + aligned.len());
        let mut rows: Vec<usize> = Vec::new();
        for (row, line) in aligned
            .iter()
            .enumerate()
            .filter_map(|(row, e)| e.source_line.map(|l| (row, l)))
        {
            if line >= rows.len() {
                rows.resize(line + 1, NO_ROW);
            }
            if rows[line] == NO_ROW {
                rows[line] = row;
            }
        }
        let rows = Arc::new(rows);
        let mut cache = self.diff_line_rows_cache.borrow_mut();
        cache.retain(|id, _| self.windows.contains_key(id));
        cache.insert(
            window_id,
            LineRows {
                tag,
                rows: rows.clone(),
            },
        );
        Some(rows)
    }

    /// First real source line at or after aligned `row`, falling back to the
    /// last real line before it.
    fn diff_line_at_or_after(aligned: &[AlignedDiffEntry], row: usize) -> usize {
        let row = row.min(aligned.len().saturating_sub(1));
        aligned[row..]
            .iter()
            .find_map(|e| e.source_line)
            .or_else(|| aligned[..row].iter().rev().find_map(|e| e.source_line))
            .unwrap_or(0)
    }

    /// True when `window_id` scrolls in painted rows: it has aligned-diff
    /// data to count them in.
    pub(crate) fn diff_row_scroll_active(&self, window_id: WindowId) -> bool {
        self.diff_aligned
            .get(&window_id)
            .is_some_and(|a| !a.is_empty())
    }

    /// Viewport height of `window_id` in painted rows.
    fn diff_viewport_rows(&self, window_id: WindowId) -> usize {
        if window_id == self.active_window_id() {
            self.effective_viewport_lines()
        } else {
            self.windows
                .get(&window_id)
                .map_or(1, |w| w.view.viewport_lines)
        }
        .max(1)
    }

    /// `scrolloff` in painted rows for a viewport `vp` rows tall: capped so
    /// the top and bottom margins can never overlap, whatever the setting.
    fn diff_scrolloff(&self, vp: usize) -> usize {
        self.settings.scrolloff.min(vp.saturating_sub(1) / 2)
    }

    /// Position, among `rows`, of the first painted row of `window_id`'s
    /// viewport: its pinned `aligned_top` (and rows scrolled off it) while
    /// that still matches `scroll_top`, otherwise derived from `scroll_top`
    /// (backed up over leading filler rows).
    pub(crate) fn diff_top_position(&self, window_id: WindowId, rows: &[usize]) -> Option<usize> {
        let aligned = self.diff_aligned.get(&window_id)?;
        let view = &self.windows.get(&window_id)?.view;
        let pinned = view
            .aligned_top
            .filter(|&top| top < aligned.len())
            .filter(|&top| Self::diff_line_at_or_after(aligned, top) == view.scroll_top);
        let (row, sub) = match pinned {
            Some(top) => (top, view.aligned_top_sub),
            None => {
                let seek = self
                    .diff_row_at_or_after_line(window_id, view.scroll_top)
                    .unwrap_or(aligned.len().saturating_sub(1));
                let mut k = seek;
                while k > 0 && aligned[k - 1].source_line.is_none() {
                    k -= 1;
                }
                (k, 0)
            }
        };
        let (first, end) = Self::diff_row_span(rows, row);
        let pos = if end > first {
            (first + sub).min(end - 1)
        } else {
            first
        };
        Some(pos.min(rows.len().saturating_sub(1)))
    }

    /// Range of positions in `rows` holding aligned `row`; empty, at the
    /// position `row` would take, when it is not painted.
    fn diff_row_span(rows: &[usize], row: usize) -> (usize, usize) {
        (
            rows.partition_point(|&r| r < row),
            rows.partition_point(|&r| r <= row),
        )
    }

    /// Aligned row at the top of `window_id`'s viewport, snapped to a row the
    /// pane paints.
    #[cfg(test)]
    pub(crate) fn diff_top_row(&self, window_id: WindowId) -> Option<usize> {
        self.diff_top_row_and_sub(window_id).map(|(row, _)| row)
    }

    /// Aligned row at the top of `window_id`'s viewport and how many of its
    /// screen rows are scrolled off.
    pub(crate) fn diff_top_row_and_sub(&self, window_id: WindowId) -> Option<(usize, usize)> {
        let rows = self.diff_painted_rows(window_id)?;
        let pos = self
            .diff_top_position(window_id, &rows)?
            .min(self.diff_top_limit(window_id, &rows));
        let row = *rows.get(pos)?;
        Some((row, pos - Self::diff_row_span(&rows, row).0))
    }

    /// Wrap segments `(start, end)` in chars of `line` as `window_id` paints
    /// them, or `None` when the wrap geometry is not known.
    fn diff_line_segments(&self, window_id: WindowId, line: usize) -> Option<Vec<(usize, usize)>> {
        let &(linebreak, cols_a, cols_b, _) = self.diff_heights_key(window_id).as_ref()?;
        let cols = if self.diff_window_pair.is_some_and(|(a, _)| a == window_id) {
            cols_a
        } else {
            cols_b
        };
        let text = self
            .buffer_manager
            .get(self.windows.get(&window_id)?.buffer_id)
            .map(|bs| bs.buffer.content.line(line).to_string())
            .unwrap_or_default();
        Some(compute_word_wrap_segments(
            text.trim_end_matches(['\n', '\r']),
            cols,
            linebreak,
        ))
    }

    /// Index of the segment holding char column `col`, the last one past the end.
    fn diff_segment_at(segments: &[(usize, usize)], col: usize) -> usize {
        segments
            .iter()
            .position(|&(start, end)| col >= start && col < end)
            .unwrap_or(segments.len().saturating_sub(1))
    }

    /// Positions, among `rows`, of the first and last screen row of the
    /// cursor's line, and of the row holding the cursor column.
    pub(crate) fn diff_cursor_span(
        &self,
        window_id: WindowId,
        rows: &[usize],
    ) -> Option<(usize, usize, usize)> {
        let view = &self.windows.get(&window_id)?.view;
        let (line, col) = (view.cursor.line, view.cursor.col);
        let row = self.diff_row_of_line(window_id, line)?;
        let (first, end) = Self::diff_row_span(rows, row);
        if end <= first {
            let at = first.min(rows.len().saturating_sub(1));
            return Some((at, at, at));
        }
        let mut cur = first;
        if end - first > 1 {
            if let Some(segments) = self.diff_line_segments(window_id, line) {
                let seg = Self::diff_segment_at(&segments, col);
                cur = first + seg.min(end - first - 1);
            }
        }
        Some((first, end - 1, cur))
    }

    /// Position, among `rows`, of the row holding `window_id`'s cursor.
    fn diff_cursor_position(&self, window_id: WindowId, rows: &[usize]) -> Option<usize> {
        self.diff_cursor_span(window_id, rows)
            .map(|(_, _, cur)| cur)
    }

    /// Pin `window_id`'s viewport to the painted row at `pos`, keeping
    /// `scroll_top` consistent with it.
    fn diff_set_top_position(&mut self, window_id: WindowId, rows: &[usize], pos: usize) {
        let pos = pos.min(rows.len().saturating_sub(1));
        let Some(&row) = rows.get(pos) else {
            return;
        };
        let Some(aligned) = self.diff_aligned.get(&window_id) else {
            return;
        };
        let line = Self::diff_line_at_or_after(aligned, row);
        let sub = pos - Self::diff_row_span(rows, row).0;
        if let Some(w) = self.windows.get_mut(&window_id) {
            w.view.aligned_top = Some(row);
            w.view.aligned_top_sub = sub;
            w.view.scroll_top = line;
        }
    }

    /// Nearest real source line to painted position `pos`, searching towards
    /// the end of `rows` when `forward` and towards the start otherwise, then
    /// the other way. Returns the line and its position.
    fn diff_real_line_near(
        &self,
        window_id: WindowId,
        rows: &[usize],
        pos: usize,
        forward: bool,
    ) -> Option<(usize, usize)> {
        let aligned = self.diff_aligned.get(&window_id)?;
        let at = |p: usize| aligned[rows[p]].source_line.map(|l| (l, p));
        let pos = pos.min(rows.len().checked_sub(1)?);
        let ahead = || (pos..rows.len()).find_map(at);
        let behind = || (0..=pos).rev().find_map(at);
        if forward {
            ahead().or_else(behind)
        } else {
            behind().or_else(ahead)
        }
    }

    /// Nearest real line, searching down from the start of `band` when
    /// `forward` and up from its end otherwise, that paints one of its own
    /// wrap segments on a row inside `band` (positions among `rows`). Rows a
    /// line only pads with filler do not count.
    fn diff_park_line(
        &self,
        window_id: WindowId,
        rows: &[usize],
        band: (usize, usize),
        forward: bool,
    ) -> Option<usize> {
        let (lo, hi) = (band.0, band.1.min(rows.len().checked_sub(1)?));
        let mut pos = if forward { lo } else { hi };
        while pos >= lo && pos <= hi {
            let (line, p) = self.diff_real_line_near(window_id, rows, pos, forward)?;
            if p < lo || p > hi {
                return None;
            }
            let (first, end) = Self::diff_row_span(rows, rows[p]);
            let own = self
                .diff_line_segments(window_id, line)
                .map_or(1, |segs| segs.len());
            let own_last = (first + own - 1).min(end.saturating_sub(1));
            if first.max(lo) <= own_last.min(hi) {
                return Some(line);
            }
            pos = if forward { end } else { first.checked_sub(1)? };
        }
        None
    }

    /// Scroll `window_id` by `count` painted rows (positive `delta` = down)
    /// and pull its cursor back inside the viewport, honouring `scrolloff`
    /// in rows. Returns false when the window has no aligned-diff data.
    pub(crate) fn diff_scroll_rows_with_cursor(
        &mut self,
        window_id: WindowId,
        delta: isize,
        count: usize,
    ) -> bool {
        let Some(rows) = self.diff_painted_rows(window_id) else {
            return false;
        };
        let Some(top) = self.diff_top_position(window_id, &rows) else {
            return false;
        };
        let last = rows.len() - 1;
        let new_top = if delta > 0 {
            let limit = self.diff_max_top_position(window_id, &rows).max(top);
            (top + count).min(limit).min(last)
        } else {
            top.saturating_sub(count)
        };
        self.diff_set_top_position(window_id, &rows, new_top);
        self.diff_pull_cursor_into_view(window_id, &rows, new_top);
        true
    }

    /// Move `window_id`'s cursor onto the nearest real line of the viewport
    /// starting at painted position `new_top` when it sits outside it,
    /// honouring `scrolloff`. A pane showing only filler rows has no real
    /// line to park on and keeps its cursor.
    fn diff_pull_cursor_into_view(&mut self, window_id: WindowId, rows: &[usize], new_top: usize) {
        let vp = self.diff_viewport_rows(window_id);
        let so = self.diff_scrolloff(vp);
        // A cursor on a line the aligned sequence omits (the empty line after
        // the final newline) counts as below the viewport.
        let cur = self
            .diff_cursor_position(window_id, rows)
            .unwrap_or(usize::MAX);
        let (lo, hi) = (new_top + so, new_top + vp - 1 - so);
        let forward = if cur < lo {
            true
        } else if cur > hi {
            false
        } else {
            return;
        };
        // The scrolloff band first, then any row of the viewport.
        let bands = [(lo, hi), (new_top, new_top + vp - 1)];
        let Some((line, band)) = bands.into_iter().find_map(|b| {
            self.diff_park_line(window_id, rows, b, forward)
                .map(|l| (l, b))
        }) else {
            return;
        };
        if window_id == self.active_window_id() {
            let want = self.curswant();
            self.view_mut().cursor.line = line;
            self.apply_curswant(want);
        } else {
            let buf_id = self.windows[&window_id].buffer_id;
            let max_col = self
                .buffer_manager
                .get(buf_id)
                .map(|bs| bs.buffer.line_len_chars(line).saturating_sub(1))
                .unwrap_or(0);
            let w = self.windows.get_mut(&window_id).unwrap();
            w.view.cursor.line = line;
            w.view.cursor.col = w.view.cursor.col.min(max_col);
        }
        self.diff_clamp_cursor_to_rows(window_id, rows, band.0, band.1);
    }

    /// Pull `window_id`'s cursor onto a painted real line when its pinned
    /// viewport has scrolled away from it.
    pub(crate) fn diff_keep_cursor_painted(&mut self, window_id: WindowId) {
        let Some(rows) = self.diff_painted_rows(window_id) else {
            return;
        };
        if let Some(top) = self.diff_top_position(window_id, &rows) {
            self.diff_pull_cursor_into_view(window_id, &rows, top);
        }
    }

    /// Move `window_id`'s cursor column into a wrap segment of its line whose
    /// screen row lies in `[lo, hi]` (positions among `rows`), keeping its
    /// offset within the segment where the segment is long enough. A line
    /// cut by the viewport edge is only partly painted, so the segment the
    /// column maps to may be the scrolled-off one.
    fn diff_clamp_cursor_to_rows(
        &mut self,
        window_id: WindowId,
        rows: &[usize],
        lo: usize,
        hi: usize,
    ) {
        let Some((first, last, cur)) = self.diff_cursor_span(window_id, rows) else {
            return;
        };
        let own = self
            .windows
            .get(&window_id)
            .and_then(|w| self.diff_line_segments(window_id, w.view.cursor.line))
            .map_or(1, |segs| segs.len());
        let last = last.min(first + own - 1);
        let (from, to) = (first.max(lo), last.min(hi));
        if cur >= from && cur <= to || from > to {
            return;
        }
        let Some(view) = self.windows.get(&window_id).map(|w| &w.view) else {
            return;
        };
        let (line, col) = (view.cursor.line, view.cursor.col);
        let Some(segments) = self.diff_line_segments(window_id, line) else {
            return;
        };
        let cur_seg = Self::diff_segment_at(&segments, col);
        let want_seg = (cur.clamp(from, to) - first).min(segments.len().saturating_sub(1));
        let (start, end) = segments[want_seg];
        let offset = col.saturating_sub(segments[cur_seg].0);
        let new_col = (start + offset).min(end.saturating_sub(1)).max(start);
        if let Some(w) = self.windows.get_mut(&window_id) {
            w.view.cursor.col = new_col;
        }
    }

    /// `<C-d>`/`<C-u>` in a diff pane: move the viewport and the cursor by
    /// `delta` painted rows. Returns false when the active window has no
    /// aligned-diff data.
    pub(crate) fn diff_scroll_and_move_rows(&mut self, delta: isize) -> bool {
        let wid = self.active_window_id();
        let Some(rows) = self.diff_painted_rows(wid) else {
            return false;
        };
        let (Some(top), Some(cur)) = (
            self.diff_top_position(wid, &rows),
            self.diff_cursor_position(wid, &rows),
        ) else {
            return false;
        };
        let last = rows.len() - 1;
        let step = delta.unsigned_abs();
        let (new_top, new_cur) = if delta >= 0 {
            ((top + step).min(last), (cur + step).min(last))
        } else {
            (top.saturating_sub(step), cur.saturating_sub(step))
        };
        let Some((line, line_pos)) = self.diff_real_line_near(wid, &rows, new_cur, delta >= 0)
        else {
            return false;
        };
        let new_top = if delta >= 0 {
            let reach = (line_pos + 1).saturating_sub(self.diff_viewport_rows(wid));
            let limit = self.diff_max_top_position(wid, &rows).max(reach).max(top);
            new_top.min(limit)
        } else {
            new_top
        };
        self.diff_set_top_position(wid, &rows, new_top);
        self.land_vertical_scroll_cursor(line);
        let vp = self.diff_viewport_rows(wid);
        self.diff_clamp_cursor_to_rows(wid, &rows, new_top, new_top + vp - 1);
        true
    }

    /// Keep the active window's cursor line inside its painted-row viewport,
    /// counting filler and wrapped rows toward the viewport height: all of a
    /// wrapped line when it fits, else its first row. Returns false when the
    /// window has no aligned-diff data.
    pub(crate) fn ensure_cursor_visible_diff_rows(&mut self) -> bool {
        let wid = self.active_window_id();
        let Some(rows) = self.diff_painted_rows(wid) else {
            return false;
        };
        let (Some(top), Some((first, last))) = (
            self.diff_top_position(wid, &rows),
            self.diff_cursor_focus(wid, &rows),
        ) else {
            return false;
        };
        let vp = self.effective_viewport_lines();
        // Margins shrink so the rows the cursor needs are never pushed out.
        let so = self
            .diff_scrolloff(vp.max(1))
            .min(vp.saturating_sub(last + 1 - first) / 2);
        let new_top = if first < top + so {
            first.saturating_sub(so)
        } else if vp > 0 && last + so + 1 > top + vp {
            (last + so + 1 - vp).min(first)
        } else {
            top
        };
        let new_top = new_top.min(self.diff_top_limit(wid, &rows));
        self.diff_set_top_position(wid, &rows, new_top);
        true
    }
}
