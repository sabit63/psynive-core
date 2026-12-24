//! Markdown primitives for writing model input.

use std::fmt::Write;

pub(super) const TITLE: &str = "# Input data\n";

fn delimiter_len(value: &str, minimum: usize) -> usize {
    let longest = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    minimum.max(longest + 1)
}

fn delimiter(value: &str, minimum: usize) -> String {
    "`".repeat(delimiter_len(value, minimum))
}

/// A backtick fence longer than any backtick run in `text`, so `text` cannot close it.
pub fn fence(text: &str) -> String {
    delimiter(text, 3)
}

pub(super) fn text_bytes(value: &str) -> usize {
    value.len() + 2 * delimiter_len(value, 3) + "text\n\n\n".len()
}

fn code_span(out: &mut String, value: &str) {
    let fence = delimiter(value, 1);
    let needs_padding = |c: char| c == '`' || c.is_whitespace();
    // Separate the delimiters even for an empty value.
    let padding =
        if value.is_empty() || value.starts_with(needs_padding) || value.ends_with(needs_padding) {
            " "
        } else {
            ""
        };
    write!(out, "{fence}{padding}{value}{padding}{fence}")
        .expect("writing to a String cannot fail");
}

pub(super) fn text(out: &mut String, value: &str) {
    let fence = fence(value);
    // The final LF belongs to the framing, even if the value already ends in CR or LF.
    writeln!(out, "{fence}text\n{value}\n{fence}").expect("writing to a String cannot fail");
}

pub(super) fn fields(out: &mut String, fields: &[(&str, Option<&str>)]) {
    let mut follows_fence = false;
    for &(key, value) in fields {
        if follows_fence {
            out.push('\n');
        }
        follows_fence = false;
        write!(out, "- {key}:").expect("writing to a String cannot fail");
        match value {
            None => out.push_str(" null\n"),
            Some(value) if value.contains(['\r', '\n']) => {
                out.push_str("\n\n");
                text(out, value);
                follows_fence = true;
            }
            Some(value) => {
                out.push(' ');
                code_span(out, value);
                out.push('\n');
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/markdown.rs"]
mod tests;
