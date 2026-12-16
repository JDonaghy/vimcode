//! Aligned-row scrolling for diff panes.
//!
//! A diff pane paints one screen row per entry of its aligned sequence that
//! survives folding: every source line outside a closed fold, plus the filler
//! rows standing above such a line and the filler rows after the last source
//! line (padding opposite a tail the other file has).
//! Scrolling and cursor visibility are measured in those painted rows, so a
//! block of filler rows scrolls row by row and counts toward the viewport
//! height. All positions below are indices into the painted-row list.
//!
//! The viewport never scrolls past the shorter pane's last real line, so no
//! pane ever paints only filler; the longer pane's tail still scrolls into
//! view opposite blank filler below that line.

use super::*;
use std::sync::Arc;

/// A cached painted-row list and the inputs it was built from.
pub(crate) struct PaintedRows {
    key: (u64, bool),
    folds: Vec<(usize, usize)>,
    rows: Option<Arc<Vec<usize>>>,
    /// Aligned row of the last real source line the window paints.
    last_real: Option<usize>,
}

impl Engine {
    /// Aligned-sequence indices of the rows `window_id` paints, in order, or
    /// `None` when the window has no aligned-diff data or paints nothing.
    /// The list is reused until the aligned data, the window's folds or the
    /// hide-unchanged setting change.
    pub(crate) fn diff_painted_rows(&self, window_id: WindowId) -> Option<Arc<Vec<usize>>> {
        let aligned = self.diff_aligned.get(&window_id)?;
        if aligned.is_empty() {
            return None;
        }
        let view = &self.windows.get(&window_id)?.view;
        let mut folds: Vec<(usize, usize)> = view.folds.iter().map(|f| (f.start, f.end)).collect();
        folds.sort_unstable();
        let key = (self.diff_aligned_rev, self.diff_unchanged_hidden);
        if let Some(c) = self.diff_painted_rows_cache.borrow().get(&window_id) {
            if c.key == key && c.folds == folds {
                return c.rows.clone();
            }
        }
        self.diff_painted_row_rebuilds
            .set(self.diff_painted_row_rebuilds.get() + 1);
        let rows = Self::build_diff_painted_rows(aligned, &folds);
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
                folds,
                rows: rows.clone(),
                last_real,
            },
        );
        rows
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
    /// at: the last painted row at or before the earliest last real line of
    /// the window and of the windows it is scroll-bound to, so each of those
    /// panes still paints a real line.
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
        rows.partition_point(|&r| r <= limit).saturating_sub(1)
    }

    /// Largest top position that keeps `window_id`'s cursor row painted even
    /// when the cursor sits in a tail longer than the viewport, otherwise
    /// `diff_max_top_position`.
    fn diff_top_limit(&self, window_id: WindowId, rows: &[usize]) -> usize {
        let max_top = self.diff_max_top_position(window_id, rows);
        match self.diff_cursor_position(window_id, rows) {
            Some(cur) => max_top.max((cur + 1).saturating_sub(self.diff_viewport_rows(window_id))),
            None => max_top,
        }
    }

    /// Painted rows for `aligned` given its window's sorted closed `folds`.
    fn build_diff_painted_rows(
        aligned: &[AlignedDiffEntry],
        folds: &[(usize, usize)],
    ) -> Option<Arc<Vec<usize>>> {
        let (mut next_fold, mut max_end) = (0usize, None::<usize>);
        let mut rows = Vec::with_capacity(aligned.len());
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
                    rows.extend(start..i);
                }
                rows.push(i);
            }
            filler_start = None;
        }
        // Filler after the last source line is always painted.
        if let Some(start) = filler_start {
            rows.extend(start..aligned.len());
        }
        (!rows.is_empty()).then(|| Arc::new(rows))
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
    /// viewport: its pinned `aligned_top` while that still matches
    /// `scroll_top`, otherwise derived from `scroll_top` (backed up over
    /// leading filler rows).
    pub(crate) fn diff_top_position(&self, window_id: WindowId, rows: &[usize]) -> Option<usize> {
        let aligned = self.diff_aligned.get(&window_id)?;
        let view = &self.windows.get(&window_id)?.view;
        let pinned = view
            .aligned_top
            .filter(|&top| top < aligned.len())
            .filter(|&top| Self::diff_line_at_or_after(aligned, top) == view.scroll_top);
        let row = pinned.unwrap_or_else(|| {
            let seek = aligned
                .iter()
                .position(|e| e.source_line.is_some_and(|l| l >= view.scroll_top))
                .unwrap_or(aligned.len().saturating_sub(1));
            let mut k = seek;
            while k > 0 && aligned[k - 1].source_line.is_none() {
                k -= 1;
            }
            k
        });
        Some(
            rows.partition_point(|&r| r < row)
                .min(rows.len().saturating_sub(1)),
        )
    }

    /// Aligned row at the top of `window_id`'s viewport, snapped to a row the
    /// pane paints.
    pub(crate) fn diff_top_row(&self, window_id: WindowId) -> Option<usize> {
        let rows = self.diff_painted_rows(window_id)?;
        let pos = self
            .diff_top_position(window_id, &rows)?
            .min(self.diff_top_limit(window_id, &rows));
        rows.get(pos).copied()
    }

    /// Position, among `rows`, of the row holding `window_id`'s cursor line.
    fn diff_cursor_position(&self, window_id: WindowId, rows: &[usize]) -> Option<usize> {
        let line = self.windows.get(&window_id)?.view.cursor.line;
        let row = self
            .diff_aligned
            .get(&window_id)?
            .iter()
            .position(|e| e.source_line == Some(line))?;
        Some(
            rows.partition_point(|&r| r < row)
                .min(rows.len().saturating_sub(1)),
        )
    }

    /// Pin `window_id`'s viewport to the painted row at `pos`, keeping
    /// `scroll_top` consistent with it.
    fn diff_set_top_position(&mut self, window_id: WindowId, rows: &[usize], pos: usize) {
        let Some(&row) = rows.get(pos.min(rows.len().saturating_sub(1))) else {
            return;
        };
        let Some(aligned) = self.diff_aligned.get(&window_id) else {
            return;
        };
        let line = Self::diff_line_at_or_after(aligned, row);
        if let Some(w) = self.windows.get_mut(&window_id) {
            w.view.aligned_top = Some(row);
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
    /// honouring `scrolloff`. A pane showing only filler has no real line to
    /// park on and keeps its cursor.
    fn diff_pull_cursor_into_view(&mut self, window_id: WindowId, rows: &[usize], new_top: usize) {
        let last = rows.len() - 1;
        let vp = self.diff_viewport_rows(window_id);
        let so = self.diff_scrolloff(vp);
        // A cursor on a line the aligned sequence omits (the empty line after
        // the final newline) counts as below the viewport.
        let cur = self
            .diff_cursor_position(window_id, rows)
            .unwrap_or(usize::MAX);
        let (lo, hi) = (new_top + so, new_top + vp - 1 - so);
        let target = if cur < lo {
            self.diff_real_line_near(window_id, rows, lo, true)
        } else if cur > hi {
            self.diff_real_line_near(window_id, rows, hi.min(last), false)
        } else {
            None
        };
        let Some((line, _)) = target.filter(|&(_, p)| p >= new_top && p < new_top + vp) else {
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
        true
    }

    /// Keep the active window's cursor row inside its painted-row viewport,
    /// counting filler rows toward the viewport height. Returns false when
    /// the window has no aligned-diff data.
    pub(crate) fn ensure_cursor_visible_diff_rows(&mut self) -> bool {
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
        let vp = self.effective_viewport_lines();
        let so = self.diff_scrolloff(vp.max(1));
        let new_top = if cur < top + so {
            cur.saturating_sub(so)
        } else if vp > 0 && cur + so + 1 > top + vp {
            cur + so + 1 - vp
        } else {
            top
        };
        let new_top = new_top.min(self.diff_top_limit(wid, &rows));
        self.diff_set_top_position(wid, &rows, new_top);
        true
    }
}
