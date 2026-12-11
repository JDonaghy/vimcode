mod common;
use common::*;
use vimcode_core::Mode;

// ── Forward search ────────────────────────────────────────────────────────────

#[test]
fn test_forward_search_moves_cursor() {
    let mut e = engine_with("alpha beta gamma\n");
    search_fwd(&mut e, "beta");
    // Cursor should be at start of "beta" (col 6)
    assert_cursor(&e, 0, 6);
}

#[test]
fn test_search_n_next_match() {
    let mut e = engine_with("foo bar foo baz\n");
    search_fwd(&mut e, "foo");
    // `/` starts *after* the cursor, so the match under the cursor at
    // col 0 is skipped (verified against Neovim).
    assert_cursor(&e, 0, 8);
    // n wraps back round to the first match
    press(&mut e, 'n');
    assert_cursor(&e, 0, 0);
}

#[test]
fn test_search_big_n_reverse() {
    let mut e = engine_with("foo bar foo baz\n");
    search_fwd(&mut e, "foo");
    assert_cursor(&e, 0, 8);
    // n wraps to the first match
    press(&mut e, 'n');
    assert_cursor(&e, 0, 0);
    // N reverses, wrapping back to the second
    press(&mut e, 'N');
    assert_cursor(&e, 0, 8);
}

#[test]
fn test_backward_search() {
    let mut e = engine_with("foo bar foo\n");
    // Start from end of line
    press(&mut e, '$');
    search_bwd(&mut e, "foo");
    // Should find the second "foo" (at col 8)
    assert_cursor(&e, 0, 8);
}

#[test]
fn test_search_wrap_around() {
    let mut e = engine_with("foo\nbar\nfoo\n");
    search_fwd(&mut e, "foo");
    assert_cursor(&e, 2, 0);
    // n wraps past the end of the buffer to the first match
    press(&mut e, 'n');
    assert_cursor(&e, 0, 0);
    press(&mut e, 'n');
    assert_cursor(&e, 2, 0);
}

#[test]
fn test_star_word_search() {
    let mut e = engine_with("word hello word\n");
    // Move cursor to first "word"
    assert_cursor(&e, 0, 0);
    // * searches for "word" forward
    press(&mut e, '*');
    // "word hello word" — second "word" starts at col 11
    // 'w'=0,'o'=1,'r'=2,'d'=3,' '=4,'h'=5,'e'=6,'l'=7,'l'=8,'o'=9,' '=10,'w'=11
    assert_cursor(&e, 0, 11);
}

#[test]
fn test_hash_backward_search() {
    let mut e = engine_with("word hello word\n");
    // Move to second "word" (col 12)
    press(&mut e, '$');
    press(&mut e, 'b');
    // # searches backward for "word"
    press(&mut e, '#');
    // Should land on first "word" at col 0
    assert_cursor(&e, 0, 0);
}

#[test]
fn test_search_not_found_message() {
    let mut e = engine_with("hello world\n");
    search_fwd(&mut e, "xyzzy");
    // Should set a "not found" message
    assert_msg_contains(&e, "not found");
}

// ── :s substitute ─────────────────────────────────────────────────────────────

#[test]
fn test_substitute_basic() {
    let mut e = engine_with("hello world\n");
    exec(&mut e, "s/hello/goodbye/");
    assert_buf(&e, "goodbye world\n");
}

#[test]
fn test_substitute_global_flag() {
    let mut e = engine_with("foo foo foo\n");
    exec(&mut e, "s/foo/bar/g");
    assert_buf(&e, "bar bar bar\n");
}

#[test]
fn test_substitute_case_insensitive() {
    let mut e = engine_with("Hello World\n");
    exec(&mut e, "s/hello/goodbye/i");
    assert_buf(&e, "goodbye World\n");
}

#[test]
fn test_substitute_percent_range() {
    let mut e = engine_with("foo\nfoo\nfoo\n");
    exec(&mut e, "%s/foo/bar/g");
    assert_buf(&e, "bar\nbar\nbar\n");
}

#[test]
fn test_substitute_undo() {
    let mut e = engine_with("hello world\n");
    exec(&mut e, "s/hello/goodbye/");
    assert_buf(&e, "goodbye world\n");
    press(&mut e, 'u');
    assert_buf(&e, "hello world\n");
}

// ── Search + change ───────────────────────────────────────────────────────────

#[test]
fn test_search_then_cw_change_word() {
    let mut e = engine_with("foo bar\n");
    // Search lands cursor on "foo"
    search_fwd(&mut e, "foo");
    assert_cursor(&e, 0, 0);
    // cw changes the word
    press(&mut e, 'c');
    press(&mut e, 'w');
    assert_mode(&e, Mode::Insert);
    type_chars(&mut e, "baz");
    press_key(&mut e, "Escape");
    let content = buf(&e);
    assert!(
        content.contains("baz"),
        "expected 'baz' after cw, got: {content:?}"
    );
}

#[test]
fn test_search_n_multi_line() {
    let mut e = engine_with("alpha\nfoo\nbeta\nfoo\n");
    search_fwd(&mut e, "foo");
    assert_cursor(&e, 1, 0); // first "foo" on line 1
    press(&mut e, 'n');
    assert_cursor(&e, 3, 0); // second "foo" on line 3
}

// ── Incremental search ────────────────────────────────────────────────────────

#[test]
fn test_search_escape_restores_cursor() {
    let mut e = engine_with("hello world\n");
    let (orig_line, orig_col) = (e.cursor().line, e.cursor().col);
    // Enter search mode
    press(&mut e, '/');
    type_chars(&mut e, "world");
    // Escape before confirming — cursor should return to original position
    press_key(&mut e, "Escape");
    assert_cursor(&e, orig_line, orig_col);
    assert_mode(&e, Mode::Normal);
}

// These tests drive the engine through the same `/` command line a user
// types and assert on the resulting cursor position. The engine uses the
// Vim regex syntax, which supports metacharacters like `^`, `\<`, `\d\+`,
// and anchors that must be properly interpreted by the regex engine.

#[test]
fn test_regex_caret_anchor() {
    let mut e = engine_with("a foo\nfoo b\n");
    search_fwd(&mut e, "^foo");
    // Only the line-2 "foo" is at the start of a line.
    assert_cursor(&e, 1, 0);
}

#[test]
fn test_regex_dollar_anchor() {
    let mut e = engine_with("foo a\na foo\n");
    search_fwd(&mut e, "foo$");
    assert_cursor(&e, 1, 2);
}

#[test]
fn test_regex_word_boundaries() {
    let mut e = engine_with("foobar foo\n");
    search_fwd(&mut e, "\\<foo\\>");
    // "foobar" is not a whole-word match; the standalone "foo" at col 7 is.
    assert_cursor(&e, 0, 7);
}

#[test]
fn test_regex_quantifier_and_class() {
    let mut e = engine_with("ab 123 cd\n");
    search_fwd(&mut e, "\\d\\+");
    assert_cursor(&e, 0, 3);
}

#[test]
fn test_regex_very_magic() {
    let mut e = engine_with("fooo bar\n");
    e.view_mut().cursor.col = 2;
    search_fwd(&mut e, "\\vo+");
    // Vim enumerates matches non-overlapping, so "ooo" at col 1 is the only
    // match and the search wraps back to it.
    assert_cursor(&e, 0, 1);
}

#[test]
fn test_regex_alternation_and_literal_dot() {
    let mut e = engine_with("xx bar foo\n");
    search_fwd(&mut e, "foo\\|bar");
    assert_cursor(&e, 0, 3);

    let mut e = engine_with("abc a.c\n");
    search_fwd(&mut e, "a\\.c");
    assert_cursor(&e, 0, 4);
}

#[test]
fn test_regex_zs_and_ze_trim_the_match() {
    let mut e = engine_with("foobar\n");
    search_fwd(&mut e, "foo\\zsbar");
    assert_cursor(&e, 0, 3);

    let mut e = engine_with("xbar foobar\n");
    search_fwd(&mut e, "foo\\zebar");
    assert_cursor(&e, 0, 5);
}

#[test]
fn test_regex_inline_case_override() {
    let mut e = engine_with("x FOO foo\n");
    search_fwd(&mut e, "\\cfoo");
    assert_cursor(&e, 0, 2);
}

#[test]
fn test_search_offset_end_and_begin() {
    let mut e = engine_with("foo bar baz\n");
    search_fwd(&mut e, "bar/e");
    assert_cursor(&e, 0, 6); // last char of the match

    let mut e = engine_with("foo bar baz\n");
    search_fwd(&mut e, "bar/e+1");
    assert_cursor(&e, 0, 7);

    let mut e = engine_with("foo bar baz\n");
    search_fwd(&mut e, "bar/b+2");
    assert_cursor(&e, 0, 6);
}

#[test]
fn test_search_offset_linewise() {
    let mut e = engine_with("a\nfoo\nb\nc\n");
    search_fwd(&mut e, "foo/+1");
    assert_cursor(&e, 2, 0);
}

#[test]
fn test_search_offset_survives_n() {
    let mut e = engine_with("foo bar foo bar\n");
    search_fwd(&mut e, "bar/e");
    assert_cursor(&e, 0, 6);
    press(&mut e, 'n');
    assert_cursor(&e, 0, 14);
}

#[test]
fn test_search_chained_with_semicolon() {
    let mut e = engine_with("a foo b bar\n");
    search_fwd(&mut e, "foo/;/bar");
    assert_cursor(&e, 0, 8);
}

#[test]
fn test_empty_pattern_reuses_last_search() {
    let mut e = engine_with("foo x foo x foo\n");
    search_fwd(&mut e, "foo");
    assert_cursor(&e, 0, 6);
    // `//<CR>` repeats the previous pattern.
    search_fwd(&mut e, "");
    assert_cursor(&e, 0, 12);
}

#[test]
fn test_count_before_slash() {
    let mut e = engine_with("a foo foo foo\n");
    press(&mut e, '3');
    press(&mut e, '/');
    type_chars(&mut e, "foo");
    press_key(&mut e, "Return");
    assert_cursor(&e, 0, 10);
}

#[test]
fn test_n_and_big_n_after_backward_search() {
    let mut e = engine_with("bar\nfoo\nbar\nbar\n");
    e.view_mut().cursor.line = 3;
    search_bwd(&mut e, "bar");
    assert_cursor(&e, 2, 0);
    // After `?`, `n` keeps going backwards …
    press(&mut e, 'n');
    assert_cursor(&e, 0, 0);
    // … and `N` reverses, i.e. goes forward.
    press(&mut e, 'N');
    assert_cursor(&e, 2, 0);
}

#[test]
fn test_forward_then_backward_resets_n_direction() {
    let mut e = engine_with("bar\nfoo\nbar\nbar\n");
    search_fwd(&mut e, "bar");
    assert_cursor(&e, 2, 0);
    search_bwd(&mut e, "bar");
    assert_cursor(&e, 0, 0);
    // `n` now follows the *backward* direction of the last search.
    press(&mut e, 'n');
    assert_cursor(&e, 3, 0);
}

#[test]
fn test_star_sets_a_whole_word_pattern_reusable_by_sub() {
    let mut e = engine_with("foo bar foo\n");
    press(&mut e, '*');
    assert_cursor(&e, 0, 8);
    // `*` set the last search pattern, so `:%s//X/g` reuses it.
    exec(&mut e, "%s//X/g");
    assert_eq!(buf(&e).trim_end(), "X bar X");
}

#[test]
fn test_invalid_pattern_is_rejected_not_matched_literally() {
    // A pattern the engine cannot translate must produce an error, never a
    // silent fall-back to literal matching. Some Vim regex atoms remain
    // untranslatable: `\&` (branch concat) is not exposed by either `regex`
    // or `fancy_regex`. The buffer contains the pattern verbatim, so a
    // literal fall-back would find a match here.
    let mut e = engine_with("a foo\\&f b\n");
    search_fwd(&mut e, "foo\\&f");
    assert!(
        e.message.contains("branch concat"),
        "expected a rejection message, got {:?}",
        e.message
    );
    // The cursor did not move to a bogus "literal" match.
    assert_cursor(&e, 0, 0);
}

#[test]
fn test_lookaround_pattern_is_no_longer_rejected() {
    // Look-around patterns like `\@=` are zero-width, so `/foo\(bar\)\@=`
    // lands on the 'f' of the "foo" that is followed by "bar". Searching
    // from col 0 skips the match under the cursor, so the qualifying "foo"
    // is the second one.
    let mut e = engine_with("foobaz x foobar\n");
    search_fwd(&mut e, "foo\\(bar\\)\\@=");
    assert_eq!(e.message, "match 1 of 1");
    assert_cursor(&e, 0, 9);
}

#[test]
fn test_search_pattern_backreference_matches_repeated_text() {
    // `\1` inside a *pattern* back-references the text `\(foo\)`
    // captured earlier in that same pattern, so `/\(foo\)\1` must land on
    // "foofoo" — not on the lone "foo" at col 0, and not on a literal "1".
    let mut e = engine_with("foo foofoo bar\n");
    search_fwd(&mut e, "\\(foo\\)\\1");
    assert_cursor(&e, 0, 4);
    // The search-count indicator counts matches through the same compiled
    // pattern: "foofoo" is the only one, so the lone "foo" at col 0 is not
    // being counted as a match of `\(foo\)\1`.
    assert_eq!(e.message, "match 1 of 1");
}

#[test]
fn test_search_pattern_backreference_reports_not_found_when_unrepeated() {
    // The same pattern must *fail* when the capture is not immediately
    // repeated — i.e. `\1` is executed, not dropped on the floor.
    let mut e = engine_with("foo bar foo\n");
    search_fwd(&mut e, "\\(foo\\)\\1");
    assert!(
        e.message.contains("Pattern not found"),
        "expected not-found, got {:?}",
        e.message
    );
    assert_cursor(&e, 0, 0);
}

#[test]
fn test_substitute_with_pattern_backreference() {
    // `:s` shares the same compiled pattern path, so `\1` must work there too
    // — and the replacement's own `\1` still refers to group 1's text.
    let mut e = engine_with("xx aa yy\n");
    exec(&mut e, "s/\\(a\\)\\1/[\\1]/");
    assert_eq!(buf(&e).trim_end(), "xx [a] yy");
}

#[test]
fn test_substitute_confirm_flag_prompts_before_touching_the_buffer() {
    // The `c` flag opens a confirm prompt — and critically, nothing is
    // substituted before the user answers.
    let mut e = engine_with("a a\n");
    exec(&mut e, "%s/a/b/gc");
    assert!(
        e.message
            .contains("replace with b? (y)es/(n)o/(a)ll/(q)uit/(l)ast"),
        "expected the :s_c prompt, got {:?}",
        e.message
    );
    assert_eq!(buf(&e).trim_end(), "a a");
    // The prompt parks the cursor on the pending match, not the line's
    // first non-blank.
    assert_cursor(&e, 0, 0);
}

#[test]
fn test_substitute_confirm_y_and_n_replace_only_the_confirmed_matches() {
    let mut e = engine_with("a a a\n");
    exec(&mut e, "%s/a/b/gc");
    // y on the first match — applied immediately (see the dedicated
    // mid-loop test below for proof it doesn't wait for the loop to end).
    press(&mut e, 'y');
    // n skips the second, y takes the third.
    press(&mut e, 'n');
    press(&mut e, 'y');
    assert_eq!(buf(&e).trim_end(), "b a b");
    // Prompt is gone and a report replaced it.
    assert!(
        !e.message.contains("replace with"),
        "prompt should be dismissed, got {:?}",
        e.message
    );
}

#[test]
fn test_substitute_confirm_y_applies_immediately_not_at_loop_end() {
    // The confirm prompt applies and paints each confirmed match right away,
    // so the user watches it change before deciding on the next one. This test
    // asserts on the buffer mid-loop to verify per-answer application rather
    // than applying all matches at once at the end.
    let mut e = engine_with("a a a\n");
    exec(&mut e, "%s/a/b/gc");
    assert_eq!(
        buf(&e).trim_end(),
        "a a a",
        "nothing is substituted before the first answer"
    );
    press(&mut e, 'y');
    assert_eq!(
        buf(&e).trim_end(),
        "b a a",
        "the confirmed match must already be visible in the buffer right \
         after 'y', while the other two candidates are still pending"
    );
    press(&mut e, 'y');
    assert_eq!(buf(&e).trim_end(), "b b a");
    press(&mut e, 'n');
    assert_eq!(buf(&e).trim_end(), "b b a", "'n' must not touch the buffer");
}

#[test]
fn test_substitute_confirm_next_prompt_cursor_tracks_earlier_length_change() {
    // Every candidate's position is precomputed once against
    // the *original*, unmodified buffer text, but each confirmed answer is
    // now spliced into the live buffer immediately (previous test). A
    // replacement that's a different length than what it replaced shifts
    // every later match's actual position in the live buffer -- the next
    // prompt must land on the real match, not on the original (now-stale)
    // column.
    let mut e = engine_with("aa aa\n");
    exec(&mut e, "%s/aa/bbbb/gc");
    press(&mut e, 'y');
    assert_eq!(buf(&e).trim_end(), "bbbb aa");
    // The first match's replacement grew the line by 2 chars ("aa" ->
    // "bbbb"), so the second "aa" -- originally at column 3 -- now lives at
    // column 5.
    assert_cursor(&e, 0, 5);
    assert!(
        e.message.contains("replace with bbbb?"),
        "expected the prompt for the second match, got {:?}",
        e.message
    );
}

#[test]
fn test_substitute_confirm_loop_undoes_as_a_single_step() {
    // Applying each answer live (instead of one combined
    // splice at the end) must not turn `:s///gc` into several separate
    // undo steps -- `u` still undoes the whole confirm loop's worth of
    // confirmed substitutions at once, exactly like a plain `:s///g` would.
    let mut e = engine_with("a a a\n");
    exec(&mut e, "%s/a/b/gc");
    press(&mut e, 'y');
    press(&mut e, 'y');
    press(&mut e, 'y');
    assert_eq!(buf(&e).trim_end(), "b b b");
    press(&mut e, 'u');
    assert_eq!(
        buf(&e).trim_end(),
        "a a a",
        "a single 'u' must undo every confirmed match from the loop, not \
         just the last one"
    );
}

#[test]
fn test_substitute_confirm_a_replaces_the_rest_and_q_stops() {
    // `a` answers "all remaining".
    let mut e = engine_with("a a a\n");
    exec(&mut e, "%s/a/b/gc");
    press(&mut e, 'n');
    press(&mut e, 'a');
    assert_eq!(buf(&e).trim_end(), "a b b");

    // `q` quits, keeping only what was already confirmed.
    let mut e = engine_with("a a a\n");
    exec(&mut e, "%s/a/b/gc");
    press(&mut e, 'y');
    press(&mut e, 'q');
    assert_eq!(buf(&e).trim_end(), "b a a");
}

#[test]
fn test_substitute_confirm_ctrl_c_quits_like_escape() {
    // `<C-c>`/`<C-[>` aren't in `:h :s_c`'s
    // documented answer set, but they're the same "get me out of here"
    // aliases for `<Esc>` this codebase already recognizes in Insert mode
    // -- a stuck confirm prompt should quit on them too, not
    // silently re-prompt the same candidate forever.
    let mut e = engine_with("a a a\n");
    exec(&mut e, "%s/a/b/gc");
    press(&mut e, 'y');
    ctrl(&mut e, 'c');
    assert_eq!(
        buf(&e).trim_end(),
        "b a a",
        "<C-c> must quit the loop, keeping only what was already confirmed"
    );
    assert!(
        !e.message.contains("replace with"),
        "prompt should be dismissed after <C-c>, got {:?}",
        e.message
    );
}

#[test]
fn test_substitute_confirm_prompt_swallows_normal_mode_keys() {
    // While the prompt is up, an unrelated key must not fall through to
    // Normal mode and edit the buffer — it re-prompts the same candidate.
    let mut e = engine_with("a a\n");
    exec(&mut e, "%s/a/b/gc");
    press(&mut e, 'x');
    assert_eq!(buf(&e).trim_end(), "a a");
    assert!(
        e.message.contains("replace with b?"),
        "expected the prompt to persist, got {:?}",
        e.message
    );
    // The loop is still live: y still answers the first match.
    press(&mut e, 'y');
    press(&mut e, 'y');
    assert_eq!(buf(&e).trim_end(), "b b");
}

#[test]
fn test_substitute_confirm_many_lines_mixed_answers_does_not_panic() {
    // A wide, many-candidate confirm loop across many lines, answered with
    // a mix of y/n/a -- regression coverage for the live-position
    // bookkeeping (`confirm_sub_live_char_pos`/`begin_confirm_sub_prompt`)
    // that must keep agreeing with the real buffer however many answers
    // have landed so far, however many lines are involved.
    let mut lines = String::new();
    for i in 0..11 {
        lines.push_str(&format!("dev{i} dev dev\n"));
    }
    let mut e = engine_with(&lines);
    exec(&mut e, "%s/dev/qa/gc");
    // First few candidates: y, n, y -- exercises both confirmed and
    // skipped matches shifting later candidates' live positions.
    press(&mut e, 'y');
    press(&mut e, 'n');
    press(&mut e, 'y');
    // Finish the rest with 'a' ("all remaining") in one shot.
    press(&mut e, 'a');
    assert!(
        !e.message.contains("replace with"),
        "the loop must have run to completion, got {:?}",
        e.message
    );
    // Each "dev{i}" line has 3 candidates: the "dev" prefix inside "dev{i}"
    // itself, then two standalone "dev"s. y/n/y decides the first line's
    // three (confirm, skip, confirm), 'a' takes every remaining one on the
    // other 10 lines -- so exactly the one skipped match ("n") should
    // survive anywhere in the buffer.
    let out = buf(&e);
    assert_eq!(
        out.matches("dev").count(),
        1,
        "exactly the skipped match ('n') must survive, got: {out:?}"
    );
    assert_eq!(out.lines().next().unwrap(), "qa0 dev qa");
    for line in out.lines().skip(1) {
        assert!(
            !line.contains("dev"),
            "'a' must have replaced every remaining candidate, got: {line:?}"
        );
    }
}

#[test]
fn test_substitute_confirm_multiline_replacement_shifts_later_line_numbers() {
    // `\r` in a replacement inserts a literal newline (`expand_replacement`),
    // growing the live buffer's line count mid-loop -- exactly the
    // "a multiline match, or a `\r` in the replacement" case
    // `begin_confirm_sub_prompt`'s doc calls out. The next prompt must land
    // on the real, post-growth line, not the candidate's frozen original
    // line number.
    let mut e = engine_with("foo dev bar\nbaz dev qux\n");
    exec(&mut e, "%s/dev/AA\\rBB/gc");
    press(&mut e, 'y');
    // "foo dev bar" (line 0) became "foo AA" / "BB bar" (lines 0-1), so the
    // second candidate -- originally on line 1 -- now lives on line 2, at
    // the same column ("baz " is 4 chars).
    assert_eq!(buf(&e), "foo AA\nBB bar\nbaz dev qux\n");
    assert_cursor(&e, 2, 4);
    assert!(
        e.message.contains("replace with AA\nBB?"),
        "expected the prompt for the second candidate, got {:?}",
        e.message
    );
    press(&mut e, 'y');
    assert_eq!(buf(&e), "foo AA\nBB bar\nbaz AA\nBB qux\n");
}

#[test]
fn test_substitute_confirm_aborts_cleanly_when_mouse_click_switches_window_mid_loop() {
    // Every offset the confirm loop tracks is only ever valid against the
    // buffer `:s///c` was invoked on. `Engine::mouse_click` switches the
    // active window/buffer directly -- it has no idea a confirm loop is
    // running, and doesn't go through `handle_confirm_sub_key` at all. The
    // next 'y'/'n' must abort the loop instead of splicing buffer A's
    // stashed offsets into whatever text buffer B happens to hold.
    let mut e = engine_with("dev dev dev\n");
    let window_a = e.active_window_id();
    exec(&mut e, "new");
    let window_b = e.active_window_id();
    assert_ne!(window_a, window_b, "`:new` must open a second window");

    e.mouse_click(window_a, 0, 0);
    exec(&mut e, "%s/dev/qa/gc");
    assert!(
        e.message.contains("replace with qa?"),
        "expected the :s_c prompt, got {:?}",
        e.message
    );

    // Click into window B -- same mechanism as the bug report: a split
    // click mid-loop, bypassing the confirm loop's own key handler.
    e.mouse_click(window_b, 0, 0);
    press(&mut e, 'y');

    assert_eq!(
        buf(&e),
        "",
        "the aborted loop must not splice buffer A's offsets into buffer B"
    );
    assert!(
        !e.message.contains("replace with"),
        "the confirm loop must have aborted, got {:?}",
        e.message
    );

    // Buffer A itself is untouched -- the loop never got to confirm
    // anything before the window switch invalidated it.
    e.mouse_click(window_a, 0, 0);
    assert_eq!(buf(&e), "dev dev dev\n");
}

#[test]
fn test_substitute_confirm_escape_after_window_switch_reaches_the_new_window() {
    // Once the user has clicked into another window, the stale confirm loop
    // must not keep swallowing keys meant for that window: Insert mode
    // entered there has to be exitable with <Esc>, and buffer A's undo
    // group must still be closed on buffer A.
    let mut e = engine_with("dev dev\n");
    let window_a = e.active_window_id();
    exec(&mut e, "new");
    let window_b = e.active_window_id();

    e.mouse_click(window_a, 0, 0);
    exec(&mut e, "%s/dev/qa/gc");
    press(&mut e, 'y');
    assert_eq!(buf(&e), "qa dev\n");

    e.mouse_click(window_b, 0, 0);
    press(&mut e, 'i');
    type_chars(&mut e, "hi");
    press_key(&mut e, "Escape");
    assert_eq!(e.mode, Mode::Normal, "<Esc> must leave Insert mode in B");
    assert_eq!(buf(&e), "hi\n", "B must receive the typed text");
    assert!(!e.message.contains("replace with"), "got {:?}", e.message);

    e.mouse_click(window_a, 0, 0);
    assert_eq!(buf(&e), "qa dev\n");
    press(&mut e, 'u');
    assert_eq!(
        buf(&e),
        "dev dev\n",
        "the confirmed substitution must undo as one step in buffer A"
    );
}

#[test]
fn test_substitute_confirm_n_exhausting_after_window_switch_leaves_other_window_alone() {
    // A bare 'n' that runs the loop off its last candidate would normally
    // re-land the cursor and commit the undo group -- after a window switch
    // that must not touch window B's cursor or undo state.
    let mut e = engine_with("dev dev\n");
    let window_a = e.active_window_id();
    exec(&mut e, "new");
    let window_b = e.active_window_id();
    type_chars(&mut e, "ione\ntwo\nthree");
    press_key(&mut e, "Escape");
    let b_text = buf(&e);

    e.mouse_click(window_a, 0, 0);
    exec(&mut e, "%s/dev/qa/gc");
    press(&mut e, 'y');

    e.mouse_click(window_b, 2, 2);
    let before = e.cursor().clone();
    press(&mut e, 'n');
    assert!(!e.message.contains("replace with"), "got {:?}", e.message);
    assert_eq!(e.cursor().line, before.line, "B's cursor must not move");
    assert_eq!(e.cursor().col, before.col, "B's cursor must not move");
    assert_eq!(buf(&e), b_text);

    e.mouse_click(window_a, 0, 0);
    press(&mut e, 'u');
    assert_eq!(buf(&e), "dev dev\n");
}
