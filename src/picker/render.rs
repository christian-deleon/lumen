//! Synchronized-output ANSI frame renderer for the inline picker drawer.

use std::collections::HashSet;
use std::fmt::Write as _;

use unicode_width::UnicodeWidthChar;

use crate::config::ColorsConfig;
use crate::highlight::{HighlightEnv, highlight_line};

use super::state::FilteredEntry;
use super::{ItemSource, PickerItem, PickerState, ScopeMode};

const PROMPT_WIDTH: usize = 2;

struct RenderCtx<'a> {
    width: usize,
    env: Option<&'a dyn HighlightEnv>,
    colors: Option<&'a ColorsConfig>,
}

/// Format a compact relative age string (e.g. `now`, `4m`, `2h`, `5d`, `3w`, `2mo`).
pub fn format_relative_age(ts: Option<u64>, now: u64) -> String {
    let Some(t) = ts.filter(|&v| v > 0) else {
        return String::new();
    };
    let delta = now.saturating_sub(t);
    if delta < 60 {
        "now".to_string()
    } else if delta < 3_600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3_600)
    } else if delta < 604_800 {
        format!("{}d", delta / 86_400)
    } else if delta < 2_592_000 {
        format!("{}w", delta / 604_800)
    } else {
        format!("{}mo", delta / 2_592_000)
    }
}

/// Render the entire inline picker drawer (`drawer_height` rows, `cols` columns) wrapped in
/// synchronized output (`\x1b[?2026h...\x1b[?2026l`).
///
/// Assumes cursor begins at row 0, col 0 of the drawer and returns the cursor to the query
/// insertion column on row 0. Emits zero terminal queries.
pub fn render_picker_frame(
    state: &mut PickerState,
    cols: usize,
    drawer_height: usize,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
) -> String {
    let width = cols.max(20);
    let height = drawer_height.max(5);

    let selected_text = state
        .selected_item()
        .map(|it| it.text.clone())
        .unwrap_or_default();
    let show_preview =
        height >= 7 && (display_width(&selected_text) + 14 > width || selected_text.contains('\n'));
    let preview_rows = if show_preview { 2 } else { 0 };
    let list_rows = height.saturating_sub(2 + preview_rows);
    state.ensure_visible(list_rows);

    let mut out = String::with_capacity(width * height * 2);
    out.push_str("\x1b[?2026h");

    render_header_row(&mut out, state, width);
    render_hints_row(&mut out, state.source_mode, width);

    let rctx = RenderCtx { width, env, colors };
    let items = state.active_items();
    for row_idx in 0..list_rows {
        out.push_str("\r\n");
        let filt_idx = state.scroll_offset + row_idx;
        let Some(entry) = state.filtered.get(filt_idx) else {
            out.push_str("\x1b[K");
            continue;
        };
        let is_sel = filt_idx == state.selected;
        render_list_row(
            &mut out,
            &items[entry.item_idx],
            entry,
            state,
            is_sel,
            &rctx,
        );
    }

    if show_preview {
        render_preview_strip(&mut out, &selected_text, width);
    }

    let drawn_rows = 2 + list_rows + preview_rows;
    position_cursor(&mut out, state, width, drawn_rows);
    out.push_str("\x1b[?2026l");
    out
}

fn render_header_row(out: &mut String, state: &PickerState, width: usize) {
    let total = state.active_items().len();
    let matched = state.filtered.len();
    let source_pill = match state.source_mode {
        ItemSource::History => "HIST",
        ItemSource::Catalog => "CATALOG",
        ItemSource::Completions => "COMPLETE",
        ItemSource::SubcommandTree => "TREE",
    };
    let sort_pill = if state.source_mode == ItemSource::History {
        format!(" {}", state.sort_mode.label())
    } else {
        String::new()
    };
    let scope_pill =
        if state.source_mode == ItemSource::History && state.scope_mode == ScopeMode::CurrentDir {
            format!(" [{}]", truncate_plain(&state.scope_label, 14))
        } else {
            String::new()
        };
    let loading_pill = if state.loading { " …" } else { "" };
    let notice_pill = state
        .status_notice
        .as_deref()
        .map_or_else(String::new, |n| format!(" ({n})"));
    let right_plain = format!(
        "{matched}/{total} [{source_pill}{sort_pill}]{scope_pill}{loading_pill}{notice_pill}"
    );
    let right_w = display_width(&right_plain);

    let max_query_w = width.saturating_sub(PROMPT_WIDTH + right_w + 2);
    let visible_query = truncate_plain(&state.query, max_query_w);
    let query_w = display_width(&visible_query);
    let pad = width.saturating_sub(PROMPT_WIDTH + query_w + right_w);

    out.push('\r');
    out.push_str("\x1b[1;36m❯\x1b[0m ");
    out.push_str(&visible_query);
    for _ in 0..pad {
        out.push(' ');
    }
    if right_w < width {
        let _ = write!(out, "\x1b[38;5;244m{right_plain}\x1b[0m");
    }
    out.push_str("\x1b[K\r\n");
}

fn render_hints_row(out: &mut String, source_mode: ItemSource, width: usize) {
    let hints = match source_mode {
        ItemSource::History => "^S sort  ^D dir  ^T catalog  ^X del  ↵ pick  Esc cancel",
        ItemSource::Catalog => "^T history  ↵ pick  Esc cancel",
        ItemSource::Completions | ItemSource::SubcommandTree => "Tab/↑↓ move  ↵ pick  Esc cancel",
    };
    let hints_trunc = truncate_plain(hints, width.saturating_sub(2));
    let rem = width.saturating_sub(display_width(&hints_trunc) + 2);
    out.push_str("\x1b[38;5;239m─ ");
    out.push_str(&hints_trunc);
    out.push(' ');
    for _ in 0..rem.saturating_sub(1) {
        out.push('─');
    }
    out.push_str("\x1b[0m\x1b[K");
}

fn render_list_row(
    out: &mut String,
    item: &PickerItem,
    entry: &FilteredEntry,
    state: &PickerState,
    is_sel: bool,
    ctx: &RenderCtx<'_>,
) {
    if is_sel {
        out.push_str("\x1b[48;5;236m\x1b[1;36m▸ \x1b[0;48;5;236m");
    } else {
        out.push_str("  ");
    }

    let mut used_cols = 2usize;

    if state.source_mode == ItemSource::History {
        if item.in_current_scope {
            out.push_str("\x1b[32m●\x1b[0m");
            if is_sel {
                out.push_str("\x1b[48;5;236m");
            }
            out.push(' ');
        } else {
            out.push_str("  ");
        }
        used_cols += 2;

        let age = format_relative_age(item.timestamp, state.now);
        let age_col = format!("{age:>4} ");
        let _ = write!(out, "\x1b[38;5;242m{age_col}\x1b[0m");
        if is_sel {
            out.push_str("\x1b[48;5;236m");
        }
        used_cols += 5;
    }

    let avail = ctx.width.saturating_sub(used_cols + 1);
    let single_line = item.text.replace('\n', " ↵ ");
    let pos_set: HashSet<usize> = entry.positions.iter().copied().collect();

    if !item.description.is_empty() && avail > 20 {
        let cmd_budget = (avail / 2).max(16).min(avail);
        let (rendered_cmd, cmd_w) =
            render_styled_command(&single_line, &pos_set, cmd_budget, is_sel, ctx);
        out.push_str(&rendered_cmd);
        let desc_budget = avail.saturating_sub(cmd_w + 2);
        if desc_budget > 3 {
            out.push_str("  \x1b[38;5;242m");
            out.push_str(&truncate_plain(&item.description, desc_budget));
        }
    } else {
        let (rendered_cmd, _) = render_styled_command(&single_line, &pos_set, avail, is_sel, ctx);
        out.push_str(&rendered_cmd);
    }

    out.push_str("\x1b[0m\x1b[K");
}

fn render_preview_strip(out: &mut String, selected_text: &str, width: usize) {
    out.push_str("\r\n\x1b[38;5;239m");
    for _ in 0..width.saturating_sub(1) {
        out.push('─');
    }
    out.push_str("\x1b[0m\x1b[K\r\n");
    let preview_single = selected_text.replace('\n', " ↵ ");
    let preview_trunc = truncate_plain(&preview_single, width.saturating_sub(2));
    let _ = write!(out, "\x1b[38;5;250m {preview_trunc}\x1b[0m\x1b[K");
}

fn position_cursor(out: &mut String, state: &PickerState, width: usize, drawn_rows: usize) {
    if drawn_rows > 1 {
        let up = drawn_rows - 1;
        let _ = write!(out, "\x1b[{up}A");
    }
    let cursor_prefix = &state.query[..state.cursor_byte.min(state.query.len())];
    let cursor_col = (PROMPT_WIDTH + display_width(cursor_prefix)).min(width.saturating_sub(1));
    out.push('\r');
    if cursor_col > 0 {
        let _ = write!(out, "\x1b[{cursor_col}C");
    }
}

fn render_styled_command(
    text: &str,
    match_positions: &HashSet<usize>,
    max_cols: usize,
    selected: bool,
    ctx: &RenderCtx<'_>,
) -> (String, usize) {
    if max_cols == 0 {
        return (String::new(), 0);
    }
    let spans = ctx
        .env
        .map(|e| highlight_line(text, None, e))
        .unwrap_or_default();
    let total_w = display_width(text);
    let truncating = total_w > max_cols;
    let budget = if truncating {
        max_cols.saturating_sub(1)
    } else {
        max_cols
    };

    let mut out = String::with_capacity(text.len() + 32);
    let mut used = 0usize;
    let mut span_idx = 0usize;

    for (char_idx, (byte_idx, ch)) in text.char_indices().enumerate() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        while span_idx < spans.len() && spans[span_idx].range.end <= byte_idx {
            span_idx += 1;
        }
        let sgr = spans
            .get(span_idx)
            .filter(|s| s.range.start <= byte_idx && byte_idx < s.range.end)
            .and_then(|s| s.style.sgr_with(ctx.colors));

        if match_positions.contains(&char_idx) {
            if selected {
                out.push_str("\x1b[1;36;48;5;236m");
            } else {
                out.push_str("\x1b[1;36m");
            }
            out.push(ch);
            out.push_str(if selected {
                "\x1b[0;48;5;236m"
            } else {
                "\x1b[0m"
            });
        } else if let Some(code) = sgr {
            if selected {
                let _ = write!(out, "\x1b[0;{code};48;5;236m{ch}\x1b[0;48;5;236m");
            } else {
                let _ = write!(out, "\x1b[0;{code}m{ch}\x1b[0m");
            }
        } else {
            out.push(ch);
        }
        used += w;
    }

    if truncating && max_cols > 0 {
        out.push('…');
        used += 1;
    }
    (out, used)
}

fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

fn truncate_plain(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut used = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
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
    use super::*;

    #[test]
    fn render_picker_frame_uses_sync_output_and_emits_no_terminal_queries() {
        let history = vec![
            PickerItem {
                text: "git status".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(1_000_000),
                frecency: 4.0,
                dir_frecency: 4.0,
                in_current_scope: true,
                source: ItemSource::History,
            },
            PickerItem {
                text: "kubectl get secrets -n prod".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(996_400),
                frecency: 24.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                source: ItemSource::History,
            },
            PickerItem {
                text: "cargo nextest run".to_string(),
                description: String::new(),
                recency_rank: 2,
                timestamp: Some(900_000),
                frecency: 12.0,
                dir_frecency: 12.0,
                in_current_scope: true,
                source: ItemSource::History,
            },
        ];
        let mut st = PickerState::new(history, Vec::new(), "kube", "lumen".to_string(), 1_000_010);
        let frame = render_picker_frame(&mut st, 80, 10, None, None);
        assert!(frame.starts_with("\x1b[?2026h"));
        assert!(frame.ends_with("\x1b[?2026l"));
        assert!(!frame.contains("\x1b[6n"));
        assert!(!frame.contains("\x1b[c"));
        assert!(frame.contains("HIST"));
        assert!(frame.contains("1/3"));
    }
}
