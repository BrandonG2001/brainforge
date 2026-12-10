//! Markdown editing commands that work on every selection at once.

use std::ops::Range;

use super::buffer::{After, Edit, EditBuffer, EditKind, Selection};

/// Wrap or unwrap each selection with an inline marker such as `**` (bold), `*`
/// (italic), `` ` `` (code), `==` (highlight) or `~~` (strikethrough).
///
/// With nothing selected it inserts a marker pair with the cursor between them, or
/// removes an empty pair around the cursor.
///
/// # Arguments
///
/// * `buffer` - Buffer to edit
/// * `marker` - The marker text
pub fn toggle_inline(buffer: &mut EditBuffer, marker: &str) {
    let width = marker.chars().count();
    let len = buffer.len_chars();
    let text_at = |range: Range<usize>| -> String {
        if range.end > len {
            return String::new();
        }
        buffer.rope().slice(range).to_string()
    };
    let mut edits = Vec::new();
    let mut selections = Vec::new();
    let mut shift = 0_usize;
    let mut removed = 0_usize;
    for selection in buffer.selections() {
        let (start, end) = (selection.start(), selection.end());
        let outside = start >= width
            && text_at(start - width..start) == marker
            && text_at(end..end + width) == marker;
        let inner_text = text_at(start..end);
        let inside = end - start >= 2 * width
            && inner_text.starts_with(marker)
            && inner_text.ends_with(marker);
        // Post-edit position: `shift` counts chars inserted and `removed` chars deleted
        // by earlier selections' edits.
        let (start_after, end_after) = (start + shift - removed, end + shift - removed);
        if outside {
            edits.push(Edit::new(start - width..start, ""));
            edits.push(Edit::new(end..end + width, ""));
            selections.push(Selection::new(start_after - width, end_after - width));
            removed += 2 * width;
        } else if inside {
            edits.push(Edit::new(start..start + width, ""));
            edits.push(Edit::new(end - width..end, ""));
            selections.push(Selection::new(start_after, end_after - 2 * width));
            removed += 2 * width;
        } else {
            edits.push(Edit::new(start..start, marker));
            edits.push(Edit::new(end..end, marker));
            selections.push(Selection::new(start_after + width, end_after + width));
            shift += 2 * width;
        }
    }
    buffer.apply(edits, After::Select(selections), EditKind::Other);
}

/// A list item's prefix, e.g. `  - [ ] ` in `  - [ ] buy milk`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListPrefix<'a> {
    indent: &'a str,
    /// `-`, `*`, `+`, or a number with `.` or `)`.
    marker: &'a str,
    /// `Some(checked)` for task items.
    task: Option<bool>,
    /// Byte length of the whole prefix, including the space after it.
    length: usize,
}

fn list_prefix(line: &str) -> Option<ListPrefix<'_>> {
    let indent_length = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent_length..];
    let marker_length = if rest.starts_with(['-', '*', '+']) {
        1
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0 && digits < 10 && rest[digits..].starts_with(['.', ')']))
            .then_some(digits + 1)?
    };
    let after_marker = &rest[marker_length..];
    if !(after_marker.is_empty() || after_marker.starts_with(' ')) {
        return None;
    }
    let mut length = indent_length + marker_length + usize::from(!after_marker.is_empty());
    let task = match after_marker.get(1..4) {
        Some("[ ]") => Some(false),
        Some("[x]" | "[X]") => Some(true),
        _ => None,
    };
    if task.is_some() {
        length += 3 + usize::from(line[length + 3..].starts_with(' '));
    }
    Some(ListPrefix {
        indent: &line[..indent_length],
        marker: &rest[..marker_length],
        task,
        length,
    })
}

/// Chars in the first `bytes` bytes of `text`.
fn chars_in(text: &str, bytes: usize) -> usize {
    text[..bytes].chars().count()
}

/// Cycle task state on every selected line: plain text or list item becomes an
/// unchecked task, unchecked becomes checked, checked becomes unchecked.
///
/// # Arguments
///
/// * `buffer` - Buffer to edit
pub fn toggle_task(buffer: &mut EditBuffer) {
    let edits = buffer
        .selected_lines()
        .into_iter()
        .map(|line| {
            let text = buffer.line_text(line);
            let start = buffer.line_start(line);
            match list_prefix(&text) {
                Some(prefix) if prefix.task.is_some() => {
                    // The box is the 3 chars before the prefix's trailing space (if any).
                    let box_end = chars_in(&text, prefix.length)
                        - usize::from(text[..prefix.length].ends_with(' '));
                    let mark = if prefix.task == Some(true) { " " } else { "x" };
                    Edit::new(start + box_end - 2..start + box_end - 1, mark)
                }
                Some(prefix) => {
                    let at = start + chars_in(&text, prefix.length);
                    let insert = if text[..prefix.length].ends_with(' ') {
                        "[ ] "
                    } else {
                        " [ ]"
                    };
                    Edit::new(at..at, insert)
                }
                None => {
                    let indent = text.len() - text.trim_start_matches([' ', '\t']).len();
                    let at = start + chars_in(&text, indent);
                    Edit::new(at..at, "- [ ] ")
                }
            }
        })
        .collect();
    buffer.apply(edits, After::MapSelections, EditKind::Other);
}

/// Make every selected line a heading of `level` (1-6), or plain text for 0.
///
/// # Arguments
///
/// * `buffer` - Buffer to edit
/// * `level` - Heading level; 0 removes the heading
pub fn set_heading(buffer: &mut EditBuffer, level: u8) {
    let hashes = "#".repeat(usize::from(level.min(6)));
    let edits = buffer
        .selected_lines()
        .into_iter()
        .map(|line| {
            let text = buffer.line_text(line);
            let start = buffer.line_start(line);
            let existing = text.bytes().take_while(|&byte| byte == b'#').count();
            let prefix_length = if (1..=6).contains(&existing) && text[existing..].starts_with(' ')
            {
                existing + 1
            } else {
                0
            };
            let wanted = if level == 0 {
                String::new()
            } else {
                format!("{hashes} ")
            };
            Edit::new(start..start + prefix_length, wanted)
        })
        .collect();
    buffer.apply(edits, After::MapSelections, EditKind::Other);
}

/// Indent (or outdent) every selected line by one tab.
///
/// # Arguments
///
/// * `buffer` - Buffer to edit
/// * `outdent` - Remove one level instead (a tab or up to four spaces)
pub fn indent(buffer: &mut EditBuffer, outdent: bool) {
    let edits = buffer
        .selected_lines()
        .into_iter()
        .map(|line| {
            let start = buffer.line_start(line);
            if !outdent {
                return Edit::new(start..start, "\t");
            }
            let text = buffer.line_text(line);
            let width = if text.starts_with('\t') {
                1
            } else {
                text.bytes()
                    .take(4)
                    .take_while(|&byte| byte == b' ')
                    .count()
            };
            Edit::new(start..start + width, "")
        })
        .collect();
    buffer.apply(edits, After::MapSelections, EditKind::Other);
}

/// True if any selected line is a list item (Tab then indents instead of inserting a tab).
pub fn on_list_item(buffer: &EditBuffer) -> bool {
    buffer
        .selected_lines()
        .into_iter()
        .any(|line| list_prefix(&buffer.line_text(line)).is_some())
}

/// Insert a line break at every selection, continuing lists: the next item gets the
/// same indent and marker (numbers count up, tasks start unchecked). Enter on an empty
/// item ends the list instead.
///
/// # Arguments
///
/// * `buffer` - Buffer to edit
pub fn newline(buffer: &mut EditBuffer) {
    let mut edits = Vec::with_capacity(buffer.selections().len());
    for selection in buffer.selections() {
        let line = buffer.line_of(selection.start());
        let text = buffer.line_text(line);
        let line_start = buffer.line_start(line);
        let column = selection.start() - line_start;
        match list_prefix(&text) {
            Some(prefix) if text[prefix.length..].trim().is_empty() && selection.is_empty() => {
                // Empty item: drop its marker, ending the list.
                let end = line_start + text.chars().count();
                edits.push(Edit::new(line_start..end, prefix.indent));
            }
            Some(prefix) if column >= chars_in(&text, prefix.length) => {
                let marker = next_marker(prefix.marker);
                let task = if prefix.task.is_some() { "[ ] " } else { "" };
                edits.push(Edit::new(
                    selection.range(),
                    format!("\n{}{marker} {task}", prefix.indent),
                ));
            }
            _ => {
                let indent_length = text.len() - text.trim_start_matches([' ', '\t']).len();
                let indent = &text[..indent_length.min(column)];
                edits.push(Edit::new(selection.range(), format!("\n{indent}")));
            }
        }
    }
    buffer.apply(edits, After::CursorAtEnds, EditKind::Other);
}

/// The marker for the item after one with `marker` (`3.` gives `4.`).
fn next_marker(marker: &str) -> String {
    let digits = marker.trim_end_matches(['.', ')']);
    match digits.parse::<u64>() {
        Ok(number) => format!("{}{}", number + 1, &marker[digits.len()..]),
        Err(_) => marker.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str, selection: Selection) -> EditBuffer {
        let mut buffer = EditBuffer::new(text);
        buffer.set_selection(selection);
        buffer
    }

    #[test]
    fn toggle_inline_wraps_and_unwraps() {
        let mut text = buffer("a word b", Selection::new(2, 6));

        toggle_inline(&mut text, "**");
        assert_eq!(text.text(), "a **word** b");
        assert_eq!(text.primary(), Selection::new(4, 8));
        toggle_inline(&mut text, "**");
        assert_eq!(text.text(), "a word b");
        assert_eq!(text.primary(), Selection::new(2, 6));

        text.set_selection(Selection::new(2, 6));
        toggle_inline(&mut text, "==");
        text.set_selection(Selection::new(2, 10));
        toggle_inline(&mut text, "==");
        assert_eq!(text.text(), "a word b");
    }

    #[test]
    fn toggle_inline_on_empty_cursor_inserts_pair() {
        let mut text = buffer("ab", Selection::cursor(1));

        toggle_inline(&mut text, "`");
        assert_eq!(text.text(), "a``b");
        assert_eq!(text.primary(), Selection::cursor(2));
        toggle_inline(&mut text, "`");
        assert_eq!(text.text(), "ab");
    }

    #[test]
    fn toggle_inline_with_two_selections_keeps_both_selected() {
        let mut text = EditBuffer::new("aa bb");
        text.set_selections(vec![Selection::new(0, 2), Selection::new(3, 5)], 0);

        toggle_inline(&mut text, "*");

        assert_eq!(text.text(), "*aa* *bb*");
        assert_eq!(
            text.selections(),
            [Selection::new(1, 3), Selection::new(6, 8)]
        );
    }

    #[test]
    fn toggle_task_cycles() {
        let mut text = buffer("buy milk", Selection::cursor(3));

        toggle_task(&mut text);
        assert_eq!(text.text(), "- [ ] buy milk");
        assert_eq!(text.primary(), Selection::cursor(9));
        toggle_task(&mut text);
        assert_eq!(text.text(), "- [x] buy milk");
        toggle_task(&mut text);
        assert_eq!(text.text(), "- [ ] buy milk");

        let mut item = buffer("  * thing", Selection::cursor(0));
        toggle_task(&mut item);
        assert_eq!(item.text(), "  * [ ] thing");
    }

    #[test]
    fn set_heading_replaces_existing_level() {
        let mut text = buffer("## Title\nbody", Selection::new(0, 10));

        set_heading(&mut text, 1);
        assert_eq!(text.text(), "# Title\n# body");
        set_heading(&mut text, 0);
        assert_eq!(text.text(), "Title\nbody");
    }

    #[test]
    fn indent_and_outdent_selected_lines() {
        let mut text = buffer("- a\n- b", Selection::new(0, 7));

        indent(&mut text, false);
        assert_eq!(text.text(), "\t- a\n\t- b");
        indent(&mut text, true);
        assert_eq!(text.text(), "- a\n- b");
        assert!(on_list_item(&text));
    }

    #[test]
    fn newline_continues_and_ends_lists() {
        let mut text = buffer("  3. item", Selection::cursor(9));
        newline(&mut text);
        assert_eq!(text.text(), "  3. item\n  4. ");

        newline(&mut text);
        assert_eq!(text.text(), "  3. item\n  ");

        let mut task = buffer("- [x] done", Selection::cursor(10));
        newline(&mut task);
        assert_eq!(task.text(), "- [x] done\n- [ ] ");

        let mut plain = buffer("\tcode", Selection::cursor(5));
        newline(&mut plain);
        assert_eq!(plain.text(), "\tcode\n\t");
    }

    #[test]
    fn list_prefix_parsing() {
        assert_eq!(list_prefix("-x"), None);
        assert_eq!(list_prefix("12) y").map(|prefix| prefix.length), Some(4));
        assert_eq!(
            list_prefix("- [x]").map(|prefix| prefix.task),
            Some(Some(true))
        );
        assert_eq!(list_prefix("text"), None);
    }
}
