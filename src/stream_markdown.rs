//! Where a streaming reply's text becomes settled markdown.
//!
//! The same rule as the Python edition's `pengy/core/stream_markdown.py`: a
//! block is settled once it can no longer change -- a blank line outside a
//! fenced code block ends one, a closed fence ends its block on the closing
//! line, and an ATX heading ends at its own newline. Everything after the last
//! settled block is still growing and renders as plain text, so a half-typed
//! construct (an open fence, `**half a bold span`, a table header without its
//! separator) is never shown formatted.

/// Length in bytes of the longest prefix of `text` that is settled markdown.
pub fn stream_markdown_prefix(text: &str) -> usize {
    let mut pos = 0usize;
    let mut committed = 0usize;
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let stripped = line.trim_start_matches(' ');
        let indent = line.len() - stripped.len();
        let body = stripped.trim_end_matches(['\r', '\n']);
        let complete = line.ends_with('\n') || line.ends_with('\r');
        if let Some((ch, flen)) = fence {
            let run = body.chars().take_while(|&c| c == ch).count();
            let after: String = body.chars().skip(run).collect();
            if indent <= 3 && complete && !body.is_empty() && run >= flen && after.trim().is_empty() {
                committed = pos + line.len();
                fence = None;
            }
        } else if indent <= 3 && (stripped.starts_with("```") || stripped.starts_with("~~~")) {
            let ch = stripped.chars().next().unwrap();
            let flen = stripped.chars().take_while(|&c| c == ch).count();
            fence = Some((ch, flen));
        } else if complete && body.trim().is_empty() {
            committed = pos + line.len();
        } else if complete && stripped.starts_with('#') {
            let hashes = stripped.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&hashes) {
                let after = stripped.chars().nth(hashes);
                if matches!(after, None | Some(' ') | Some('\t')) {
                    committed = pos + line.len();
                }
            }
        }
        pos += line.len();
    }
    committed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_line_settles_a_paragraph() {
        let text = "First **para**.\n\nNext **half";
        assert_eq!(stream_markdown_prefix(text), "First **para**.\n\n".len());
    }

    #[test]
    fn open_fence_holds_until_it_closes() {
        let open = "```python\nprint(1)\n";
        assert_eq!(stream_markdown_prefix(open), 0);
        let closed = "```python\nprint(1)\n```\n";
        assert_eq!(stream_markdown_prefix(closed), closed.len());
    }

    #[test]
    fn blank_line_inside_fence_does_not_settle() {
        let text = "para\n\n```\na\n\nb";
        assert_eq!(stream_markdown_prefix(text), "para\n\n".len());
    }

    #[test]
    fn heading_settles_on_its_own_line() {
        let text = "# Title\nstill typing **half";
        assert_eq!(stream_markdown_prefix(text), "# Title\n".len());
    }

    #[test]
    fn partial_line_is_never_settled() {
        assert_eq!(stream_markdown_prefix("# Title"), 0);
        assert_eq!(stream_markdown_prefix("para\n"), 0);
    }
}
