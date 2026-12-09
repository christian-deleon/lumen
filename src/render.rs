//! Synchronized ANSI screen frame composer layered over Readline's `rl_redisplay`.

use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar;

use crate::config::ColorsConfig;
use crate::highlight::Span;

pub struct FrameParams<'a> {
    pub prompt_cols: usize,
    pub screen_width: usize,
    pub line: &'a str,
    pub cursor_byte: usize,
    pub spans: &'a [Span],
    pub ghost: Option<&'a str>,
    pub colors: Option<&'a ColorsConfig>,
}

/// Visible column width of the last line of a Readline prompt (skipping `\x01..\x02`
/// ignore blocks and raw ANSI CSI/OSC sequences).
pub fn prompt_last_line_cols(prompt: &str) -> usize {
    let last_line = prompt.rsplit('\n').next().unwrap_or(prompt);
    let mut chars = last_line.chars().peekable();
    let mut in_ignore = false;
    let mut cols = 0usize;

    while let Some(ch) = chars.next() {
        match ch {
            '\x01' => in_ignore = true,
            '\x02' => in_ignore = false,
            _ if in_ignore => {}
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            c => cols += UnicodeWidthChar::width(c).unwrap_or(0),
        }
    }
    cols
}

/// Build a flicker-free `\x1b[?2026h...\x1b[?2026l` overpaint string assuming the physical
/// cursor starts at `cursor_byte` (where `rl_redisplay()` left it) and must return there.
pub fn compose_frame(params: &FrameParams<'_>) -> Option<String> {
    let width = params.screen_width;
    if width < 4
        || params.cursor_byte > params.line.len()
        || !params.line.is_char_boundary(params.cursor_byte)
        || has_terminal_control_chars(params.line)
    {
        return None;
    }

    let start_col = params.prompt_cols % width;
    let (mut row, mut col) = (0usize, start_col);
    let mut point_pos = None;

    for (byte_idx, ch) in params.line.char_indices() {
        if byte_idx == params.cursor_byte {
            point_pos = Some((row, col));
        }
        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col + ch_w > width {
            row += 1;
            col = 0;
        }
        col += ch_w;
        if col == width {
            row += 1;
            col = 0;
        }
    }
    let (point_row, point_col) = point_pos.unwrap_or((row, col));
    let (end_row, end_col) = (row, col);

    let ghost_rendered = if params.cursor_byte == params.line.len()
        && end_col + 1 < width
        && let Some(raw_ghost) = params.ghost
        && !raw_ghost.is_empty()
        && !has_terminal_control_chars(raw_ghost)
    {
        truncate_ghost(raw_ghost, (width - 1) - end_col)
    } else {
        String::new()
    };

    let mut out = String::with_capacity(params.line.len() + ghost_rendered.len() + 96);
    out.push_str("\x1b[?2026h");

    if point_row > 0 {
        let _ = write!(out, "\x1b[{point_row}A");
    }
    out.push('\r');
    if start_col > 0 {
        let _ = write!(out, "\x1b[{start_col}C");
    }

    let mut active_sgr: Option<&str> = None;
    if params.spans.is_empty() {
        out.push_str(params.line);
    } else {
        for span in params.spans {
            let want = span.style.sgr_with(params.colors);
            if want != active_sgr {
                match want {
                    Some(code) => {
                        let _ = write!(out, "\x1b[0;{code}m");
                    }
                    None => out.push_str("\x1b[0m"),
                }
                active_sgr = want;
            }
            out.push_str(params.line.get(span.range.clone())?);
        }
    }

    // Resolve VT100 xenl pending-wrap when the line ended exactly on the right margin.
    if !params.line.is_empty() && end_col == 0 && end_row > 0 {
        out.push_str("\r\n");
    }

    if !ghost_rendered.is_empty() {
        let ghost_sgr = params
            .colors
            .and_then(|c| c.ghost.as_deref())
            .unwrap_or("38;5;242");
        let _ = write!(out, "\x1b[0;{ghost_sgr}m");
        out.push_str(&ghost_rendered);
        active_sgr = Some(ghost_sgr);
    }

    if active_sgr.is_some() {
        out.push_str("\x1b[0m");
    }
    out.push_str("\x1b[K");

    if end_row > point_row {
        let up = end_row - point_row;
        let _ = write!(out, "\x1b[{up}A");
    }
    out.push('\r');
    if point_col > 0 {
        let _ = write!(out, "\x1b[{point_col}C");
    }

    out.push_str("\x1b[?2026l");
    Some(out)
}

/// Returns `true` for ASCII C0/DEL, 8-bit C1 controls, or Unicode bidirectional override/isolate codepoints.
pub fn is_terminal_control_char(ch: char) -> bool {
    let code = ch as u32;
    code < 0x20
        || code == 0x7f
        || (0x80..=0x9f).contains(&code)
        || matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

pub fn has_terminal_control_chars(text: &str) -> bool {
    text.chars().any(is_terminal_control_char)
}

/// Replace terminal control and bidirectional override characters with single-column visible glyphs (1-to-1 char map).
pub fn sanitize_for_terminal(text: &str) -> String {
    if !has_terminal_control_chars(text) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push('↵'),
            '\r' => out.push('␍'),
            '\t' => out.push('⇥'),
            '\x1b' => out.push('␛'),
            c if is_terminal_control_char(c) => out.push('·'),
            c => out.push(c),
        }
    }
    out
}

fn truncate_ghost(ghost: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let total_cols: usize = ghost
        .chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum();
    if total_cols <= max_cols {
        return ghost.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut used = 0usize;
    let mut out = String::with_capacity(max_cols + 4);
    for ch in ghost.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::highlight::{Span, Style};

    #[test]
    fn prompt_cols_ignores_readline_markers_and_multiline_headers() {
        // Starship-style 2-line prompt with \x01...\x02 wrapped ANSI sequences.
        let prompt =
            "\x01\x1b[34m\x02~/projects/app\x01\x1b[0m\x02\n\x01\x1b[32m\x02❯\x01\x1b[0m\x02 ";
        assert_eq!(prompt_last_line_cols(prompt), 2);

        // Also handles raw CSI without \x01/\x02 markers.
        assert_eq!(prompt_last_line_cols("\x1b[1;32muser@host\x1b[0m$ "), 11);
    }

    #[test]
    fn compose_frame_caps_ghost_before_right_margin_so_viewport_never_scrolls() {
        let line = "kubectl get ";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::ValidCommand,
        }];
        // Screen width = 20, prompt = 2 ("❯ "), line = 12 => end_col = 14.
        // Max ghost columns allowed = (20 - 1) - 14 = 5 columns ("no..." -> "node…").
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 20,
            line,
            cursor_byte: line.len(),
            spans: &spans,
            ghost: Some("nodes -o wide"),
            colors: None,
        })
        .expect("frame");

        assert!(frame.starts_with("\x1b[?2026h"));
        assert!(frame.ends_with("\x1b[?2026l"));
        // Contains truncated 5-column ghost "node…" and never full "nodes -o wide".
        assert!(frame.contains("node…"));
        assert!(!frame.contains("nodes -o wide"));
        // Restores cursor to point_col = 14 on row 0.
        assert!(frame.contains("\r\x1b[14C\x1b[?2026l"));
    }

    #[test]
    fn compose_frame_handles_wrapped_typed_line_and_mid_line_cursor_return() {
        // Screen width = 10, prompt = 2, line = "echo hello world" (16 chars => total 18 cells => wraps across row 0 and row 1).
        // Cursor at byte 5 ("echo " => prompt 2 + 5 = col 7 on row 0).
        // End at prompt 2 + 16 = 18 => row 1, col 8.
        let line = "echo hello world";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 10,
            line,
            cursor_byte: 5,
            spans: &spans,
            ghost: None,
            colors: None,
        })
        .expect("frame");

        // End is on row 1, cursor is on row 0 col 7 -> must move up 1 row (\x1b[1A) and right 7 cols (\r\x1b[7C).
        assert!(frame.ends_with("\x1b[1A\r\x1b[7C\x1b[?2026l"));
    }

    #[test]
    fn compose_frame_skips_control_characters_safely() {
        let line = "echo a\nb";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        assert_eq!(
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                line,
                cursor_byte: 8,
                spans: &spans,
                ghost: None,
                colors: None,
            }),
            None
        );
    }

    #[test]
    fn compose_frame_applies_custom_color_palette_overrides() {
        let colors = ColorsConfig {
            command: Some("38;2;137;180;250".to_string()),
            ghost: Some("38;5;245".to_string()),
            ..ColorsConfig::default()
        };
        let line = "git";
        let spans = [Span {
            range: 0..3,
            style: Style::ValidCommand,
        }];
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 40,
            line,
            cursor_byte: 3,
            spans: &spans,
            ghost: Some(" status"),
            colors: Some(&colors),
        })
        .expect("frame");
        assert!(frame.contains("\x1b[0;38;2;137;180;250mgit"));
        assert!(frame.contains("\x1b[0;38;5;245m status"));
    }

    #[test]
    fn compose_frame_rejects_c1_and_bidi_controls_and_handles_invalid_span() {
        let c1_line = "echo \u{009b}31mred";
        let spans = [Span {
            range: 0..c1_line.len(),
            style: Style::Plain,
        }];
        assert_eq!(
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                line: c1_line,
                cursor_byte: c1_line.len(),
                spans: &spans,
                ghost: None,
                colors: None,
            }),
            None
        );

        let bidi_ghost = " \u{202e}evil";
        let ok_line = "echo";
        let ok_spans = [Span {
            range: 0..ok_line.len(),
            style: Style::Plain,
        }];
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 80,
            line: ok_line,
            cursor_byte: ok_line.len(),
            spans: &ok_spans,
            ghost: Some(bidi_ghost),
            colors: None,
        })
        .expect("frame");
        assert!(!frame.contains('\u{202e}'));

        let utf8_line = "echo \\é";
        let bad_spans = [
            Span {
                range: 0..5,
                style: Style::Plain,
            },
            Span {
                range: 5..7,
                style: Style::StringEscape,
            },
        ];
        assert_eq!(
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                line: utf8_line,
                cursor_byte: utf8_line.len(),
                spans: &bad_spans,
                ghost: None,
                colors: None,
            }),
            None
        );
    }
}
