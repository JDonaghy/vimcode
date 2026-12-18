mod common;
use common::*;

fn keys(e: &mut vimcode_core::Engine, seq: &[&str]) {
    for k in seq {
        match *k {
            "<Esc>" => {
                press_key(e, "Escape");
            }
            "<Left>" => {
                press_key(e, "Left");
            }
            "<Home>" => {
                press_key(e, "Home");
            }
            "<End>" => {
                press_key(e, "End");
            }
            s => type_chars(e, s),
        }
    }
}

#[test]
fn dot_after_arrow_repeats_only_the_text_typed_after_it() {
    let mut e = engine_with("abc\nabc\n");
    keys(&mut e, &["A", "X", "<Left>", "Y", "<Esc>", "j", "."]);
    assert_buf(&e, "abcYX\nabYc\n");
}

#[test]
fn dot_after_arrow_with_nothing_typed_repeats_the_earlier_insert() {
    let mut e = engine_with("abc\nabc\n");
    keys(&mut e, &["A", "X", "<Left>", "<Esc>", "j", "."]);
    assert_buf(&e, "abcX\nabcX\n");
}

#[test]
fn dot_after_arrow_drops_the_insert_count() {
    let mut e = engine_with("a\nb\n");
    keys(&mut e, &["3ix", "<Left>", "y", "<Esc>", "j", "."]);
    assert_buf(&e, "yxa\nyb\n");
}

#[test]
fn dot_after_arrow_drops_the_operator_that_started_the_insert() {
    let mut e = engine_with("foo bar\nfoo bar\n");
    keys(&mut e, &["cw", "X", "<Left>", "Y", "<Esc>", "j", "0", "."]);
    assert_buf(&e, "YX bar\nYfoo bar\n");
}

#[test]
fn dot_after_two_arrows_keeps_only_the_last_segment() {
    let mut e = engine_with("abc\nabc\n");
    keys(
        &mut e,
        &[
            "A", "X", "<Left>", "<Left>", "Y", "<Left>", "Z", "<Esc>", "j", ".",
        ],
    );
    assert_buf(&e, "abZYcX\nabZc\n");
}

#[test]
fn dot_after_home_and_end_restart_the_insert() {
    let mut e = engine_with("abc\nabc\n");
    keys(&mut e, &["A", "X", "<Home>", "Y", "<Esc>", "j", "."]);
    assert_buf(&e, "YabcX\nYabc\n");
    let mut e = engine_with("abc\nabc\n");
    keys(&mut e, &["i", "X", "<End>", "Y", "<Esc>", "j", "."]);
    assert_buf(&e, "XabcY\nabYc\n");
}
