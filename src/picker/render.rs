//! Synchronized-output ANSI frame renderer for the inline picker drawer.

use std::collections::HashSet;
use std::fmt::Write as _;

use unicode_width::UnicodeWidthChar;

use crate::config::ColorsConfig;
use crate::highlight::{HighlightEnv, highlight_line};
use crate::render::sanitize_for_terminal;

use super::state::FilteredEntry;
use super::{ItemSource, PickerItem, PickerState, ScopeMode};

const PROMPT_WIDTH: usize = 2;
const MAX_PREVIEW_LINES: usize = 4;
const MIN_LIST_ROWS_WITH_PREVIEW: usize = 3;

struct RenderCtx<'a> {
    width: usize,
    env: Option<&'a dyn HighlightEnv>,
    colors: Option<&'a ColorsConfig>,
}

impl RenderCtx<'_> {
    fn accent(&self) -> &str {
        self.colors
            .and_then(|c| c.picker_accent.as_deref())
            .unwrap_or("1;36")
    }

    fn sel_bg(&self) -> &str {
        self.colors
            .and_then(|c| c.picker_selection_bg.as_deref())
            .unwrap_or("48;5;236")
    }

    fn border(&self) -> &str {
        self.colors
            .and_then(|c| c.picker_border.as_deref())
            .unwrap_or("38;5;239")
    }

    fn muted(&self) -> &str {
        self.colors
            .and_then(|c| c.picker_muted.as_deref())
            .unwrap_or("38;5;242")
    }

    fn preview_fg(&self) -> Option<&str> {
        self.colors.and_then(|c| c.picker_preview.as_deref())
    }

    fn scope_dot(&self) -> &str {
        self.colors
            .and_then(|c| c.picker_scope_dot.as_deref())
            .unwrap_or("32")
    }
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
    let max_preview_text_lines = height
        .saturating_sub(2 + 1 + MIN_LIST_ROWS_WITH_PREVIEW)
        .min(MAX_PREVIEW_LINES);
    let show_preview = max_preview_text_lines > 0
        && (display_width(&selected_text) + 14 > width || selected_text.contains('\n'));
    let preview_lines = if show_preview {
        wrap_preview_lines(
            &selected_text,
            width.saturating_sub(2),
            max_preview_text_lines,
        )
    } else {
        Vec::new()
    };
    let preview_rows = if preview_lines.is_empty() {
        0
    } else {
        1 + preview_lines.len()
    };
    let list_rows = height.saturating_sub(2 + preview_rows);
    state.ensure_visible(list_rows);

    let rctx = RenderCtx { width, env, colors };
    let mut out = String::with_capacity(width * height * 2);
    out.push_str("\x1b[?2026h");

    let query_cursor_col = render_header_row(&mut out, state, &rctx);
    render_hints_row(&mut out, state.source_mode, &rctx);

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

    if !preview_lines.is_empty() {
        render_preview_strip(&mut out, &preview_lines, &rctx);
    }

    let drawn_rows = 2 + list_rows + preview_rows;
    position_cursor(&mut out, query_cursor_col, width, drawn_rows);
    out.push_str("\x1b[?2026l");
    out
}

fn format_scope_pill(state: &PickerState) -> Option<(String, bool)> {
    if state.source_mode != ItemSource::History {
        return None;
    }
    let pill = match state.scope_mode {
        ScopeMode::Global => return Some(("[GLOBAL]".to_string(), false)),
        ScopeMode::Session => "[SESSION]".to_string(),
        ScopeMode::Directory => {
            let raw = state.scope_labels.directory.as_deref().unwrap_or("");
            let safe = sanitize_for_terminal(raw);
            if safe.is_empty() {
                "[DIR]".to_string()
            } else {
                format!("[DIR: {}]", truncate_plain(&safe, 14))
            }
        }
        ScopeMode::GitRepo => {
            let raw = state.scope_labels.git_repo.as_deref().unwrap_or("");
            let safe = sanitize_for_terminal(raw);
            if safe.is_empty() {
                "[REPO]".to_string()
            } else {
                format!("[REPO: {}]", truncate_plain(&safe, 14))
            }
        }
        ScopeMode::Host => {
            let raw = state.scope_labels.host.as_deref().unwrap_or("");
            let safe = sanitize_for_terminal(raw);
            if safe.is_empty() {
                "[HOST]".to_string()
            } else {
                format!("[HOST: {}]", truncate_plain(&safe, 14))
            }
        }
    };
    Some((pill, true))
}

fn render_header_row(out: &mut String, state: &PickerState, ctx: &RenderCtx<'_>) -> usize {
    let width = ctx.width;
    let total = state.active_scope_total();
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
    let scope_pill = format_scope_pill(state);
    let loading_pill = if state.loading { " …" } else { "" };
    let notice_pill = state
        .status_notice
        .as_deref()
        .map_or_else(String::new, |n| format!(" ({})", sanitize_for_terminal(n)));
    let right_prefix = format!("{matched}/{total} [{source_pill}{sort_pill}]");
    let right_suffix = format!("{loading_pill}{notice_pill}");
    let scope_plain = scope_pill
        .as_ref()
        .map_or_else(String::new, |(p, _)| format!(" {p}"));
    let right_w =
        display_width(&right_prefix) + display_width(&scope_plain) + display_width(&right_suffix);

    let max_query_w = width.saturating_sub(PROMPT_WIDTH + right_w + 2);
    let clamped_cursor = state.cursor_byte.min(state.query.len());
    let safe_prefix = sanitize_for_terminal(&state.query[..clamped_cursor]);
    let safe_suffix = sanitize_for_terminal(&state.query[clamped_cursor..]);
    let safe_cursor_byte = safe_prefix.len();
    let safe_query = format!("{safe_prefix}{safe_suffix}");
    let (visible_query, cursor_offset) =
        visible_query_window(&safe_query, safe_cursor_byte, max_query_w);
    let query_w = display_width(&visible_query);
    let pad = width.saturating_sub(PROMPT_WIDTH + query_w + right_w);

    out.push('\r');
    let _ = write!(out, "\x1b[{}m❯\x1b[0m ", ctx.accent());
    out.push_str(&visible_query);
    for _ in 0..pad {
        out.push(' ');
    }
    if right_w < width {
        let _ = write!(out, "\x1b[{}m{right_prefix}\x1b[0m", ctx.muted());
        if let Some((ref pill, highlighted)) = scope_pill {
            let color = if highlighted {
                ctx.accent()
            } else {
                ctx.muted()
            };
            let _ = write!(out, " \x1b[{color}m{pill}\x1b[0m");
        }
        if !right_suffix.is_empty() {
            let _ = write!(out, "\x1b[{}m{right_suffix}\x1b[0m", ctx.muted());
        }
    }
    out.push_str("\x1b[K\r\n");
    PROMPT_WIDTH + cursor_offset
}

fn visible_query_window(query: &str, cursor_byte: usize, max_cols: usize) -> (String, usize) {
    if max_cols == 0 || query.is_empty() {
        return (String::new(), 0);
    }
    let clamped_cursor = cursor_byte.min(query.len());
    let total_w = display_width(query);
    if total_w <= max_cols {
        let cursor_w = display_width(&query[..clamped_cursor]);
        return (query.to_string(), cursor_w);
    }

    // Collect (byte_idx, char, width) so we can slice a window anchored around `clamped_cursor`.
    let chars: Vec<(usize, char, usize)> = query
        .char_indices()
        .map(|(i, c)| (i, c, UnicodeWidthChar::width(c).unwrap_or(0)))
        .collect();
    let cursor_char_idx = chars
        .iter()
        .position(|&(b, _, _)| b >= clamped_cursor)
        .unwrap_or(chars.len());

    // Prefer keeping the cursor near the right edge when typing at EOL, or centered otherwise.
    let mut start_idx = cursor_char_idx;
    let mut used = 0usize;
    while start_idx > 0 {
        let w = chars[start_idx - 1].2;
        if used + w > max_cols.saturating_sub(1) {
            break;
        }
        start_idx -= 1;
        used += w;
    }

    let mut out = String::with_capacity(max_cols + 4);
    let mut cols = 0usize;
    let mut cursor_col = 0usize;
    if start_idx > 0 && max_cols >= 2 {
        out.push('…');
        cols += 1;
    }
    for (idx, &(_, ch, w)) in chars.iter().enumerate().skip(start_idx) {
        if idx == cursor_char_idx {
            cursor_col = cols;
        }
        if cols + w > max_cols {
            break;
        }
        out.push(ch);
        cols += w;
    }
    if cursor_char_idx >= chars.len() {
        cursor_col = cols;
    }
    (out, cursor_col.min(max_cols))
}

fn render_hints_row(out: &mut String, source_mode: ItemSource, ctx: &RenderCtx<'_>) {
    let width = ctx.width;
    let hints = match source_mode {
        ItemSource::History => "^S sort  ^D scope  ^T catalog  ^X del  ↵ pick  Esc cancel",
        ItemSource::Catalog => "^T history  ↵ pick  Esc cancel",
        ItemSource::Completions | ItemSource::SubcommandTree => "Tab/↑↓ move  ↵ pick  Esc cancel",
    };
    let hints_trunc = truncate_plain(hints, width.saturating_sub(2));
    let rem = width.saturating_sub(display_width(&hints_trunc) + 2);
    let _ = write!(out, "\x1b[{}m─ ", ctx.border());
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
    let sel_bg = ctx.sel_bg();
    if is_sel {
        let _ = write!(
            out,
            "\x1b[{sel_bg}m\x1b[{}m▸ \x1b[0;{sel_bg}m",
            ctx.accent()
        );
    } else {
        out.push_str("  ");
    }

    let mut used_cols = 2usize;

    if state.source_mode == ItemSource::History {
        if item.in_current_scope {
            let _ = write!(out, "\x1b[{}m●\x1b[0m", ctx.scope_dot());
            if is_sel {
                let _ = write!(out, "\x1b[{sel_bg}m");
            }
            out.push(' ');
        } else {
            out.push_str("  ");
        }
        used_cols += 2;

        let age = format_relative_age(entry.matched_timestamp, state.now);
        let age_col = format!("{age:>4} ");
        let _ = write!(out, "\x1b[{}m{age_col}\x1b[0m", ctx.muted());
        if is_sel {
            let _ = write!(out, "\x1b[{sel_bg}m");
        }
        used_cols += 5;
    }

    let avail = ctx.width.saturating_sub(used_cols + 1);
    let single_line = sanitize_for_terminal(&item.text);
    let pos_set: HashSet<usize> = entry.positions.iter().copied().collect();

    if !item.description.is_empty() && avail > 20 {
        let cmd_budget = (avail / 2).max(16).min(avail);
        let (rendered_cmd, cmd_w) =
            render_styled_command(&single_line, &pos_set, cmd_budget, is_sel, ctx);
        out.push_str(&rendered_cmd);
        let desc_budget = avail.saturating_sub(cmd_w + 2);
        if desc_budget > 3 {
            let safe_desc = sanitize_for_terminal(&item.description);
            let _ = write!(out, "  \x1b[{}m", ctx.muted());
            out.push_str(&truncate_plain(&safe_desc, desc_budget));
        }
    } else {
        let (rendered_cmd, _) = render_styled_command(&single_line, &pos_set, avail, is_sel, ctx);
        out.push_str(&rendered_cmd);
    }

    out.push_str("\x1b[0m\x1b[K");
}

fn render_preview_strip(out: &mut String, preview_lines: &[String], ctx: &RenderCtx<'_>) {
    let width = ctx.width;
    let _ = write!(out, "\r\n\x1b[{}m", ctx.border());
    for _ in 0..width.saturating_sub(1) {
        out.push('─');
    }
    out.push_str("\x1b[0m\x1b[K");
    for line in preview_lines {
        match ctx.preview_fg() {
            Some(fg) => {
                let _ = write!(out, "\r\n\x1b[{fg}m {line}\x1b[0m\x1b[K");
            }
            None => {
                let _ = write!(out, "\r\n {line}\x1b[K");
            }
        }
    }
}

fn wrap_preview_lines(text: &str, max_cols: usize, max_lines: usize) -> Vec<String> {
    if max_cols == 0 || max_lines == 0 {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;

    'logical: for raw_line in text.split('\n') {
        let logical = sanitize_for_terminal(raw_line.trim_end_matches('\r'));
        if lines.len() == max_lines {
            truncated = true;
            break;
        }
        if logical.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut used = 0usize;
        for ch in logical.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used > 0 && used + w > max_cols {
                lines.push(std::mem::take(&mut cur));
                used = 0;
                if lines.len() == max_lines {
                    truncated = true;
                    break 'logical;
                }
            }
            cur.push(ch);
            used += w;
        }
        lines.push(cur);
    }

    if truncated && let Some(last) = lines.last_mut() {
        while display_width(last) + 1 > max_cols {
            if last.pop().is_none() {
                break;
            }
        }
        last.push('…');
    }

    lines
}

fn position_cursor(out: &mut String, query_cursor_col: usize, width: usize, drawn_rows: usize) {
    if drawn_rows > 1 {
        let up = drawn_rows - 1;
        let _ = write!(out, "\x1b[{up}A");
    }
    let cursor_col = query_cursor_col.min(width.saturating_sub(1));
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

        let sel_bg = ctx.sel_bg();
        if match_positions.contains(&char_idx) {
            if selected {
                let _ = write!(out, "\x1b[{};{sel_bg}m", ctx.accent());
            } else {
                let _ = write!(out, "\x1b[{}m", ctx.accent());
            }
            out.push(ch);
            if selected {
                let _ = write!(out, "\x1b[0;{sel_bg}m");
            } else {
                out.push_str("\x1b[0m");
            }
        } else if let Some(code) = sgr {
            if selected {
                let _ = write!(out, "\x1b[0;{code};{sel_bg}m{ch}\x1b[0;{sel_bg}m");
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
    use super::super::{ItemScopeEntry, ItemScopes, PickerKey, ScopeLabels};
    use super::*;

    fn test_labels(dir: &str) -> ScopeLabels {
        ScopeLabels {
            directory: Some(dir.to_string()),
            git_repo: None,
            host: None,
        }
    }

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
                scopes: ItemScopes::default(),
                executions: Vec::new(),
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
                scopes: ItemScopes::default(),
                executions: Vec::new(),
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
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::History,
            },
        ];
        let mut st = PickerState::new(history, Vec::new(), "kube", test_labels("lumos"), 1_000_010);
        let frame = render_picker_frame(&mut st, 80, 10, None, None);
        assert!(frame.starts_with("\x1b[?2026h"));
        assert!(frame.ends_with("\x1b[?2026l"));
        assert!(!frame.contains("\x1b[6n"));
        assert!(!frame.contains("\x1b[c"));
        assert!(frame.contains("HIST"));
        assert!(frame.contains("1/3"));
    }

    fn history_item(text: &str) -> PickerItem {
        PickerItem {
            text: text.to_string(),
            description: String::new(),
            recency_rank: 0,
            timestamp: Some(1_000_000),
            frecency: 1.0,
            dir_frecency: 1.0,
            in_current_scope: true,
            scopes: ItemScopes::default(),
            executions: Vec::new(),
            source: ItemSource::History,
        }
    }

    fn preview_lines_from_frame(frame: &str) -> Vec<&str> {
        let Some((_, after_divider)) = frame.rsplit_once("\r\n\x1b[38;5;239m──────────")
        else {
            return Vec::new();
        };
        let Some((_, rest)) = after_divider.split_once("\r\n") else {
            return Vec::new();
        };
        rest.split("\r\n").collect()
    }

    #[test]
    fn preview_wraps_long_command_across_multiple_lines_and_keeps_drawer_height() {
        let long_cmd = "clear; cd /tmp/workspace/example-project/builds/cedab994-af57-41eb-9769-77b12fba9f2e/artifacts/release/linux-x86_64/main && /usr/local/bin/deploy-tool release --confirm";
        let mut st = PickerState::new(
            vec![history_item(long_cmd)],
            Vec::new(),
            "",
            test_labels("lumos"),
            1_000_010,
        );
        let height = 12;
        let frame = render_picker_frame(&mut st, 80, height, None, None);

        let lines = preview_lines_from_frame(&frame);
        assert_eq!(lines.len(), 3, "161-char command at 78 cols needs 3 lines");
        assert!(
            lines[2].contains("--confirm"),
            "end of wrapped command should be visible on the final preview line"
        );
        assert_eq!(
            wrap_preview_lines(long_cmd, 78, 4).concat(),
            long_cmd,
            "wrapped lines should preserve the full command without truncation"
        );
        assert!(
            frame.contains(&format!("\x1b[{}A", height - 1)),
            "cursor-up must match fixed drawer height"
        );
        assert_eq!(
            frame.matches("\r\n").count(),
            height - 1,
            "total newline transitions must equal height - 1"
        );
    }

    #[test]
    fn preview_renders_multiline_command_on_separate_lines() {
        let multi = "for f in *.rs; do\n  echo \"$f\"\ndone";
        let mut st = PickerState::new(
            vec![history_item(multi)],
            Vec::new(),
            "",
            test_labels("lumos"),
            1_000_010,
        );
        let frame = render_picker_frame(&mut st, 80, 12, None, None);

        let lines = preview_lines_from_frame(&frame);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("for f in *.rs; do"));
        assert!(lines[1].contains("  echo \"$f\""));
        assert!(lines[2].contains("done"));
    }

    #[test]
    fn preview_caps_at_max_lines_with_ellipsis_and_preserves_list_rows() {
        let huge_cmd = "a".repeat(500);
        let mut st = PickerState::new(
            vec![history_item(&huge_cmd)],
            Vec::new(),
            "",
            test_labels("lumos"),
            1_000_010,
        );
        let height = 16;
        let frame = render_picker_frame(&mut st, 80, height, None, None);

        let lines = preview_lines_from_frame(&frame);
        assert_eq!(lines.len(), 4, "preview should cap at 4 wrapped lines");
        assert!(
            lines.last().is_some_and(|l| l.contains('…')),
            "capped preview should end with an ellipsis"
        );
        assert_eq!(frame.matches("\r\n").count(), height - 1);
    }

    #[test]
    fn preview_respects_small_drawer_height_leaving_list_rows() {
        let long_cmd = "x".repeat(200);
        let mut st = PickerState::new(
            vec![history_item(&long_cmd)],
            Vec::new(),
            "",
            test_labels("lumos"),
            1_000_010,
        );
        let height = 7;
        let frame = render_picker_frame(&mut st, 80, height, None, None);

        let lines = preview_lines_from_frame(&frame);
        assert_eq!(lines.len(), 1, "height 7 allows only 1 preview text line");
        assert!(lines[0].contains('…'));
        assert_eq!(frame.matches("\r\n").count(), height - 1);
    }

    #[test]
    fn long_query_scrolls_horizontally_around_cursor_without_overlapping_status_pill() {
        let query = "kubectl get pods --all-namespaces --field-selector=status.phase=Running";
        let (vis, cursor_col) = visible_query_window(query, query.len(), 20);
        assert!(
            display_width(&vis) <= 20,
            "visible window exceeded budget: {vis:?}"
        );
        assert!(
            vis.ends_with("Running"),
            "cursor at end should show tail of query, got: {vis:?}"
        );
        assert!(
            cursor_col <= 20,
            "cursor column {cursor_col} must stay within query budget"
        );
    }

    #[test]
    fn render_picker_frame_sanitizes_osc_csi_cr_c1_and_bidi_in_all_fields() {
        let evil_item = PickerItem {
            text: "file\x1b]52;c;ZXZpbA==\x07\x1b[6n\r\u{009b}31m\u{202e}txt".to_string(),
            description: "desc \x1b]0;pwned\x07 \u{202e}ok".to_string(),
            recency_rank: 0,
            timestamp: Some(1_000_000),
            frecency: 1.0,
            dir_frecency: 1.0,
            in_current_scope: true,
            scopes: ItemScopes {
                directory: Some(ItemScopeEntry {
                    timestamp: Some(1_000_000),
                    frecency: 1.0,
                }),
                ..ItemScopes::default()
            },
            executions: Vec::new(),
            source: ItemSource::History,
        };
        let mut st = PickerState::new(
            vec![evil_item],
            Vec::new(),
            "q\x1b[6n",
            test_labels("repo\x1b]0;hdr\x07"),
            1_000_010,
        );
        st.scope_mode = ScopeMode::Directory;
        let frame = render_picker_frame(&mut st, 80, 12, None, None);
        assert!(!frame.contains("\x1b]52;"));
        assert!(!frame.contains("\x1b]0;"));
        assert!(!frame.contains("\x1b[6n"));
        assert!(!frame.contains('\x07'));
        assert!(!frame.contains('\u{009b}'));
        assert!(!frame.contains('\u{202e}'));
    }

    #[test]
    fn renders_active_scope_badge_scoped_total_and_scope_relative_age() {
        let items = vec![
            PickerItem {
                text: "git status".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(1_000_000),
                frecency: 4.0,
                dir_frecency: 4.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    session: Some(ItemScopeEntry {
                        timestamp: Some(1_000_000),
                        frecency: 4.0,
                    }),
                    directory: Some(ItemScopeEntry {
                        timestamp: Some(996_400), // 1h ago in this dir
                        frecency: 4.0,
                    }),
                    git_repo: Some(ItemScopeEntry {
                        timestamp: Some(1_000_000),
                        frecency: 4.0,
                    }),
                    host: Some(ItemScopeEntry {
                        timestamp: Some(1_000_000),
                        frecency: 4.0,
                    }),
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "echo global_only".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(999_990),
                frecency: 1.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::History,
            },
        ];
        let labels = ScopeLabels {
            directory: Some("src".to_string()),
            git_repo: Some("lumos".to_string()),
            host: Some("devbox".to_string()),
        };
        let mut st = PickerState::new(items, Vec::new(), "", labels, 1_000_010);

        let f_global = render_picker_frame(&mut st, 90, 10, None, None);
        assert!(f_global.contains("[GLOBAL]"));
        assert!(f_global.contains("2/2"));
        assert!(f_global.contains("^D scope"));

        st.handle_key(PickerKey::ToggleScope, 10);
        let f_session = render_picker_frame(&mut st, 90, 10, None, None);
        assert!(f_session.contains("[SESSION]"));
        assert!(f_session.contains("1/1"));

        st.handle_key(PickerKey::ToggleScope, 10);
        let f_dir = render_picker_frame(&mut st, 90, 10, None, None);
        assert!(f_dir.contains("[DIR: src]"));
        assert!(f_dir.contains("1/1"));
        assert!(
            f_dir.contains("1h "),
            "expected directory-scoped relative age 1h in frame:\n{f_dir}"
        );

        st.handle_key(PickerKey::ToggleScope, 10);
        let f_repo = render_picker_frame(&mut st, 90, 10, None, None);
        assert!(f_repo.contains("[REPO: lumos]"));

        st.handle_key(PickerKey::ToggleScope, 10);
        let f_host = render_picker_frame(&mut st, 90, 10, None, None);
        assert!(f_host.contains("[HOST: devbox]"));
    }

    #[test]
    fn renders_matched_execution_age_when_structured_filter_is_active() {
        use super::super::PickerExecution;

        let items = vec![PickerItem {
            text: "cargo test".to_string(),
            description: String::new(),
            recency_rank: 0,
            timestamp: Some(1_000_000), // 10s ago (succeeded)
            frecency: 4.0,
            dir_frecency: 4.0,
            in_current_scope: true,
            scopes: ItemScopes::default(),
            executions: vec![
                PickerExecution {
                    timestamp: 1_000_000,
                    duration_ms: Some(1_000),
                    exit_code: Some(0),
                    cwd_id: None,
                    scope_mask: 0,
                },
                PickerExecution {
                    timestamp: 992_810, // 2h ago (failed)
                    duration_ms: Some(5_000),
                    exit_code: Some(1),
                    cwd_id: None,
                    scope_mask: 0,
                },
            ],
            source: ItemSource::History,
        }];
        let mut st = PickerState::new(items, Vec::new(), "exit:1", test_labels("lumos"), 1_000_010);
        let frame = render_picker_frame(&mut st, 80, 10, None, None);
        assert!(
            frame.contains("  2h "),
            "expected failed run age '2h', got:\n{frame}"
        );
        assert!(
            !frame.contains(" 10s "),
            "should not show unrelated passing run age '10s'"
        );
    }
}
