//! Intra-line diff: which characters differ between a pair of lines that a
//! two-way diff pairs at the same aligned row (one `Removed`, its
//! counterpart `Added`).
//!
//! The pure [`intra_line_diff_ranges`] function below never touches the
//! engine — it operates on two `&str` and returns the **character** (not
//! byte) ranges that differ on each side, so multi-byte text and tabs are
//! measured the same as any other character. The algorithm is word/token
//! level first (so a single changed word stays one unit), then refined at
//! the character level by trimming the common prefix/suffix of each
//! differing run — this is what makes a case-only flip like `quick` ->
//! `QUICK` mark tightly instead of the whole token unconditionally.
//!
//! [`Engine::window_intra_line_diff_ranges`] is the render-facing wrapper: it
//! finds `window_id`'s counterpart line via `diff_window_pair` +
//! `diff_row_of_line`, and caches the per-line result keyed on
//! `diff_aligned_rev` so repeated visible-line queries between edits are
//! O(1).

use super::*;
use std::ops::Range;

/// Lines longer than this (in chars) are skipped entirely: a diff that size
/// is almost certainly a pathological single-line file, not prose or code,
/// and word-tokenizing + diffing it has no useful answer to give.
const MAX_LINE_CHARS: usize = 2000;

/// Below this fraction of shared (matched) characters, the two lines are
/// considered "wholly different" rather than "lightly edited" — VS Code
/// skips word-level highlighting in that case too, since marking almost
/// the entire line as changed conveys nothing the whole-line background
/// didn't already.
const MIN_SIMILARITY: f64 = 0.3;

/// Bounds the Myers-diff trace below so a pathological line (every token
/// unique on both sides) can't blow up transient memory; a token-level
/// edit distance beyond this all but guarantees `MIN_SIMILARITY` would
/// reject the line anyway, so capping here just chooses a cheaper way to
/// reach the same "skip" answer.
const MAX_TOKEN_EDIT_DIST: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokStatus {
    Same,
    Removed,
    Added,
}

/// One token: a maximal run of "word" chars (alphanumeric or `_`) or a
/// maximal run of everything else (whitespace, punctuation, tabs), tagged
/// with its char range in the owning line.
#[derive(Debug, Clone)]
struct Token {
    range: Range<usize>,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Split `chars` into maximal word / non-word runs, each as a char range.
fn tokenize(chars: &[char]) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let word = is_word_char(chars[i]);
        let start = i;
        while i < chars.len() && is_word_char(chars[i]) == word {
            i += 1;
        }
        tokens.push(Token { range: start..i });
    }
    tokens
}

/// Myers LCS diff over two token sequences, compared by their underlying
/// text. Returns `None` when the edit distance exceeds
/// `MAX_TOKEN_EDIT_DIST` (treated as "too dissimilar to bother").
fn token_lcs_diff(
    a_chars: &[char],
    a_toks: &[Token],
    b_chars: &[char],
    b_toks: &[Token],
) -> Option<(Vec<TokStatus>, Vec<TokStatus>)> {
    fn text_of<'a>(chars: &'a [char], t: &Token) -> &'a [char] {
        &chars[t.range.clone()]
    }
    let n = a_toks.len();
    let m = b_toks.len();
    if n == 0 && m == 0 {
        return Some((vec![], vec![]));
    }
    if n == 0 {
        return Some((vec![], vec![TokStatus::Added; m]));
    }
    if m == 0 {
        return Some((vec![TokStatus::Removed; n], vec![]));
    }

    let max_d = (n + m).min(MAX_TOKEN_EDIT_DIST);
    let offset = max_d;
    let v_size = 2 * max_d + 1;
    let mut v = vec![0usize; v_size];
    let mut trace: Vec<Vec<usize>> = Vec::with_capacity(max_d + 1);
    let mut found_d = None;

    'outer: for d in 0..=max_d {
        trace.push(v.clone());
        for k in (-(d as isize)..=(d as isize)).step_by(2) {
            let ki = (k + offset as isize) as usize;
            let mut x = if d == 0 {
                0
            } else if k == -(d as isize) || (k != d as isize && v[ki - 1] < v[ki + 1]) {
                v[ki + 1]
            } else {
                v[ki - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && text_of(a_chars, &a_toks[x]) == text_of(b_chars, &b_toks[y]) {
                x += 1;
                y += 1;
            }
            v[ki] = x;
            if x >= n && y >= m {
                found_d = Some(d);
                break 'outer;
            }
        }
    }

    let d = found_d?;

    #[derive(Clone, Copy)]
    enum Edit {
        Insert(usize),
        Delete(usize),
    }
    let mut edits: Vec<Edit> = Vec::with_capacity(d);
    let mut cx = n;
    let mut cy = m;
    for d_step in (1..=d).rev() {
        let v_d = &trace[d_step];
        let k = cx as isize - cy as isize;
        let ki = (k + offset as isize) as usize;
        let is_insert =
            k == -(d_step as isize) || (k != d_step as isize && v_d[ki - 1] < v_d[ki + 1]);
        let prev_k = if is_insert { k + 1 } else { k - 1 };
        let prev_ki = (prev_k + offset as isize) as usize;
        let prev_x = v_d[prev_ki];
        let prev_y = (prev_x as isize - prev_k) as usize;
        if is_insert {
            edits.push(Edit::Insert(prev_y));
        } else {
            edits.push(Edit::Delete(prev_x));
        }
        cx = prev_x;
        cy = prev_y;
    }
    edits.reverse();

    let mut da = vec![TokStatus::Same; n];
    let mut db = vec![TokStatus::Same; m];
    for edit in &edits {
        match *edit {
            Edit::Delete(x) => da[x] = TokStatus::Removed,
            Edit::Insert(y) => db[y] = TokStatus::Added,
        }
    }
    Some((da, db))
}

/// Group `da`/`db` into `(removed_token_indices, added_token_indices)`
/// change blocks, walking both sequences' `Same` tokens in lockstep (valid
/// because the LCS that produced them pairs them up 1:1 in order).
fn group_changes(da: &[TokStatus], db: &[TokStatus]) -> Vec<(Vec<usize>, Vec<usize>)> {
    let mut groups = Vec::new();
    let mut i = 0;
    let mut j = 0;
    while i < da.len() || j < db.len() {
        if i < da.len() && j < db.len() && da[i] == TokStatus::Same && db[j] == TokStatus::Same {
            i += 1;
            j += 1;
            continue;
        }
        let mut removed = Vec::new();
        while i < da.len() && da[i] != TokStatus::Same {
            removed.push(i);
            i += 1;
        }
        let mut added = Vec::new();
        while j < db.len() && db[j] != TokStatus::Same {
            added.push(j);
            j += 1;
        }
        if removed.is_empty() && added.is_empty() {
            // Defensive: the paired Same counts should always match: bump
            // both forward rather than loop forever if they don't.
            i += 1;
            j += 1;
            continue;
        }
        groups.push((removed, added));
    }
    groups
}

/// Length of the common prefix and (non-overlapping) common suffix of two
/// char slices.
fn common_edges(left: &[char], right: &[char]) -> (usize, usize) {
    let max_shared = left.len().min(right.len());
    let mut prefix = 0;
    while prefix < max_shared && left[prefix] == right[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < max_shared - prefix
        && left[left.len() - 1 - suffix] == right[right.len() - 1 - suffix]
    {
        suffix += 1;
    }
    (prefix, suffix)
}

/// Differing character ranges for the left side and the right side of a
/// pair of lines, returned together by [`intra_line_diff_ranges`].
type SideRanges = (Vec<Range<usize>>, Vec<Range<usize>>);

/// Differing character ranges between `left` and `right`, one `Vec` per
/// side, or `None` when the pair should not be intra-line highlighted at
/// all (identical lines still return `Some` with empty `Vec`s — only a
/// too-long or too-dissimilar pair is skipped via `None`).
pub(crate) fn intra_line_diff_ranges(left: &str, right: &str) -> Option<SideRanges> {
    if left == right {
        return Some((Vec::new(), Vec::new()));
    }
    let a_chars: Vec<char> = left.chars().collect();
    let b_chars: Vec<char> = right.chars().collect();
    if a_chars.len() > MAX_LINE_CHARS || b_chars.len() > MAX_LINE_CHARS {
        return None;
    }

    let a_toks = tokenize(&a_chars);
    let b_toks = tokenize(&b_chars);
    let (da, db) = token_lcs_diff(&a_chars, &a_toks, &b_chars, &b_toks)?;

    let matched_chars: usize = a_toks
        .iter()
        .zip(da.iter())
        .filter(|(_, s)| **s == TokStatus::Same)
        .map(|(t, _)| t.range.len())
        .sum();
    let total_chars = a_chars.len().max(b_chars.len()).max(1);
    if (matched_chars as f64) / (total_chars as f64) < MIN_SIMILARITY {
        return None;
    }

    let mut left_ranges = Vec::new();
    let mut right_ranges = Vec::new();
    for (removed, added) in group_changes(&da, &db) {
        let left_range = (!removed.is_empty())
            .then(|| a_toks[removed[0]].range.start..a_toks[*removed.last().unwrap()].range.end);
        let right_range = (!added.is_empty())
            .then(|| b_toks[added[0]].range.start..b_toks[*added.last().unwrap()].range.end);
        match (left_range, right_range) {
            (Some(lr), Some(rr)) => {
                let (prefix, suffix) = common_edges(&a_chars[lr.clone()], &b_chars[rr.clone()]);
                let lr_tight = lr.start + prefix..lr.end - suffix;
                let rr_tight = rr.start + prefix..rr.end - suffix;
                if !lr_tight.is_empty() {
                    left_ranges.push(lr_tight);
                }
                if !rr_tight.is_empty() {
                    right_ranges.push(rr_tight);
                }
            }
            (Some(lr), None) => left_ranges.push(lr),
            (None, Some(rr)) => right_ranges.push(rr),
            (None, None) => {}
        }
    }

    Some((left_ranges, right_ranges))
}

/// Per-window cache of [`Engine::intra_line_diff_ranges`] results, tagged
/// with the `diff_aligned_rev` they were computed from.
pub(crate) struct IntraLineDiffCache {
    rev: u64,
    ranges: HashMap<usize, Vec<Range<usize>>>,
}

impl IntraLineDiffCache {
    pub(crate) fn new() -> Self {
        Self {
            rev: 0,
            ranges: HashMap::new(),
        }
    }
}

impl Engine {
    /// Character ranges (not byte) within `window_id`'s buffer line
    /// `line_idx` that differ from its counterpart on the other side of the
    /// diff, or an empty `Vec` when there is no counterpart line, the pair
    /// is unchanged, or the pair was skipped (too long / too dissimilar —
    /// see [`intra_line_diff_ranges`]).
    ///
    /// Lazily computed and cached per window, keyed on `diff_aligned_rev`
    /// — a non-edit keypress that repaints the same lines costs O(1) once
    /// every visible line has been queried once since the last diff
    /// recompute.
    pub(crate) fn window_intra_line_diff_ranges(
        &self,
        window_id: WindowId,
        line_idx: usize,
    ) -> Vec<Range<usize>> {
        {
            let cache = self.intra_line_diff_cache.borrow();
            if let Some(c) = cache.get(&window_id) {
                if c.rev == self.diff_aligned_rev {
                    if let Some(ranges) = c.ranges.get(&line_idx) {
                        return ranges.clone();
                    }
                }
            }
        }
        let ranges = self.compute_intra_line_diff_ranges(window_id, line_idx);
        let mut cache = self.intra_line_diff_cache.borrow_mut();
        cache.retain(|id, _| self.windows.contains_key(id));
        let entry = cache
            .entry(window_id)
            .or_insert_with(IntraLineDiffCache::new);
        if entry.rev != self.diff_aligned_rev {
            entry.rev = self.diff_aligned_rev;
            entry.ranges.clear();
        }
        entry.ranges.insert(line_idx, ranges.clone());
        ranges
    }

    /// `Buffer::content.line(line_idx)` as a `String` with its trailing EOL
    /// stripped — the text form [`intra_line_diff_ranges`] (module-level
    /// function) compares.
    fn diff_line_text(&self, window_id: WindowId, line_idx: usize) -> Option<String> {
        let bid = self.windows.get(&window_id)?.buffer_id;
        let buffer = &self.buffer_manager.get(bid)?.buffer;
        if line_idx >= buffer.len_lines() {
            return None;
        }
        let text = buffer.content.line(line_idx).to_string();
        Some(text.trim_end_matches(['\n', '\r']).replace('\0', ""))
    }

    fn compute_intra_line_diff_ranges(
        &self,
        window_id: WindowId,
        line_idx: usize,
    ) -> Vec<Range<usize>> {
        let Some((a_win, b_win)) = self.diff_window_pair else {
            return Vec::new();
        };
        let is_a = window_id == a_win;
        let is_b = window_id == b_win;
        if !is_a && !is_b {
            return Vec::new();
        }
        let other_win = if is_a { b_win } else { a_win };

        let Some(row) = self.diff_row_of_line(window_id, line_idx) else {
            return Vec::new();
        };
        let Some(other_line) = self
            .diff_aligned
            .get(&other_win)
            .and_then(|v| v.get(row))
            .and_then(|e| e.source_line)
        else {
            // No counterpart at this aligned row — a pure insertion/deletion,
            // which this function never highlights.
            return Vec::new();
        };

        let Some(own_text) = self.diff_line_text(window_id, line_idx) else {
            return Vec::new();
        };
        let Some(other_text) = self.diff_line_text(other_win, other_line) else {
            return Vec::new();
        };

        let (left_text, right_text) = if is_a {
            (&own_text, &other_text)
        } else {
            (&other_text, &own_text)
        };
        let Some((left_ranges, right_ranges)) = intra_line_diff_ranges(left_text, right_text)
        else {
            return Vec::new();
        };
        if is_a {
            left_ranges
        } else {
            right_ranges
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_lines_have_no_ranges() {
        let (l, r) = intra_line_diff_ranges("the quick brown fox", "the quick brown fox").unwrap();
        assert!(l.is_empty());
        assert!(r.is_empty());
    }

    #[test]
    fn case_flip_marks_only_the_flipped_word() {
        let (l, r) = intra_line_diff_ranges("the quick brown fox", "the QUICK brown fox").unwrap();
        assert_eq!(l, vec![4..9]);
        assert_eq!(r, vec![4..9]);
    }

    #[test]
    fn word_replaced_marks_only_that_word() {
        let (l, r) = intra_line_diff_ranges("the quick brown fox", "the quick red fox").unwrap();
        // "brown" (10..15) replaced by "red" (10..13).
        assert_eq!(l, vec![10..15]);
        assert_eq!(r, vec![10..13]);
    }

    #[test]
    fn appended_suffix_marks_only_the_suffix() {
        let (l, r) =
            intra_line_diff_ranges("the quick brown fox", "the quick brown fox (edited)").unwrap();
        assert!(l.is_empty(), "nothing removed from the left side: {l:?}");
        assert_eq!(r, vec![19..28]);
    }

    #[test]
    fn multi_byte_case_flip_uses_char_not_byte_indices() {
        // 'é'/'É' and 'ö'/'Ö' are 2 bytes each in UTF-8 but 1 char each —
        // char-index ranges must stay correct despite that.
        let (l, r) = intra_line_diff_ranges("héllo wörld", "héllo wÖrld").unwrap();
        assert_eq!(l, vec![7..8]);
        assert_eq!(r, vec![7..8]);
    }

    #[test]
    fn tabs_are_preserved_as_separators() {
        let (l, r) = intra_line_diff_ranges("a\tb\tc", "a\tB\tc").unwrap();
        assert_eq!(l, vec![2..3]);
        assert_eq!(r, vec![2..3]);
    }

    #[test]
    fn fully_different_lines_are_skipped() {
        assert_eq!(
            intra_line_diff_ranges("the quick brown fox", "zzz yyy xxx www"),
            None
        );
    }

    #[test]
    fn very_long_line_is_skipped() {
        let long_a = "a".repeat(MAX_LINE_CHARS + 1);
        let long_b = "b".repeat(MAX_LINE_CHARS + 1);
        assert_eq!(intra_line_diff_ranges(&long_a, &long_b), None);
    }
}
