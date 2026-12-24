use super::*;

#[test]
fn fence_exceeds_every_backtick_run() {
    assert_eq!(fence("plain"), "```");
    assert_eq!(fence("```\n# heading\n````"), "`````");
}

#[test]
fn fields_delimit_empty_multiline_and_backtick_values() {
    let mut out = String::new();
    fields(
        &mut out,
        &[
            ("empty", Some("")),
            ("body", Some("a\nb")),
            ("tick", Some("`a``")),
            ("missing", None),
        ],
    );
    assert_eq!(
        out,
        "- empty: `  `\n- body:\n\n```text\na\nb\n```\n\n- tick: ``` `a`` ```\n- missing: null\n"
    );
}
#[test]
fn text_keeps_trailing_newline_and_outgrows_embedded_fence() {
    let mut out = String::new();
    text(&mut out, "a\n```\n");
    assert_eq!(out, "````text\na\n```\n\n````\n");
}
