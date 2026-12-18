//! Typed text that looks like key notation (`<CR>`, `<Left>`, `<Paste:…>`)
//! must replay as literal text through `.` and `@a`, not as the named key.

mod common;
use common::*;
use vimcode_core::RegType;

fn esc(e: &mut vimcode_core::Engine) {
    press_key(e, "Escape");
}

#[test]
fn dot_repeats_typed_cr_notation_as_text() {
    let mut e = engine_with("a\nb\n");
    type_chars(&mut e, "A<CR>x");
    esc(&mut e);
    type_chars(&mut e, "j.");
    assert_buf(&e, "a<CR>x\nb<CR>x\n");
}

#[test]
fn dot_repeats_typed_lt_notation_as_text() {
    let mut e = engine_with("a\nb\n");
    type_chars(&mut e, "A<lt>");
    esc(&mut e);
    type_chars(&mut e, "j.");
    assert_buf(&e, "a<lt>\nb<lt>\n");
}

#[test]
fn dot_repeats_typed_paste_token_as_text() {
    let mut e = engine_with("a\nb\n");
    type_chars(&mut e, "A<Paste:41>");
    esc(&mut e);
    type_chars(&mut e, "j.");
    assert_buf(&e, "a<Paste:41>\nb<Paste:41>\n");
}

#[test]
fn macro_replays_typed_left_notation_as_text() {
    let mut e = engine_with("a\nb\n");
    type_chars(&mut e, "qaA<Left>");
    esc(&mut e);
    type_chars(&mut e, "jq@a");
    drain_macro_queue(&mut e);
    assert_buf(&e, "a<Left>\nb<Left>\n");
}

#[test]
fn macro_register_without_escaping_still_replays_keys() {
    // A register written in the unescaped notation (e.g. persisted before
    // `<lt>` existed, or set by hand) keeps its key meaning.
    let mut e = engine_with("a\nb\n");
    e.registers
        .insert('a', ("Ax<CR>y\x1b".to_string(), RegType::Charwise));
    type_chars(&mut e, "@a");
    drain_macro_queue(&mut e);
    assert_buf(&e, "ax\ny\nb\n");
}
