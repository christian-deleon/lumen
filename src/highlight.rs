//! Bash command-line lexer, `LS_COLORS` path classifier, and bracket matcher.

use std::fs;
use std::ops::Range;
use std::path::PathBuf;

use crate::config::ColorsConfig;
use crate::subcommands::{builtin_nested_subcommands, builtin_subcommands};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Style {
    Plain,
    ValidCommand,
    Builtin,
    Alias,
    Wrapper,
    Keyword,
    Subcommand,
    InvalidCommand,
    Error,
    String,
    StringEscape,
    Flag,
    Operator,
    Redirect,
    Variable,
    Number,
    Glob,
    Url,
    Comment,
    MatchingBracket,
    Path(String),
}

impl Style {
    pub fn sgr(&self) -> Option<&str> {
        match self {
            Self::Plain => None,
            Self::ValidCommand => Some("32"),
            Self::Builtin => Some("92"),
            Self::Alias => Some("1;36"),
            Self::Wrapper => Some("1;32"),
            Self::Keyword => Some("1;35"),
            Self::Subcommand => Some("94"),
            Self::InvalidCommand => Some("1;31"),
            Self::Error => Some("1;91"),
            Self::String => Some("33"),
            Self::StringEscape | Self::MatchingBracket => Some("1;93"),
            Self::Flag => Some("36"),
            Self::Operator => Some("35"),
            Self::Redirect => Some("93"),
            Self::Variable => Some("95"),
            Self::Number => Some("96"),
            Self::Glob => Some("1;95"),
            Self::Url => Some("4;94"),
            Self::Comment => Some("38;5;242"),
            Self::Path(code) => Some(code.as_str()),
        }
    }

    /// Resolve the SGR code using user overrides from `colors`, falling back to built-in defaults.
    pub fn sgr_with<'a>(&'a self, colors: Option<&'a ColorsConfig>) -> Option<&'a str> {
        let Some(c) = colors else {
            return self.sgr();
        };
        match self {
            Self::Plain => c.plain.as_deref(),
            Self::ValidCommand => c.command.as_deref(),
            Self::Builtin => c.builtin.as_deref(),
            Self::Alias => c.alias.as_deref(),
            Self::Wrapper => c.wrapper.as_deref(),
            Self::Keyword => c.keyword.as_deref(),
            Self::Subcommand => c.subcommand.as_deref(),
            Self::InvalidCommand => c.invalid.as_deref(),
            Self::Error => c.error.as_deref(),
            Self::String => c.string.as_deref(),
            Self::StringEscape => c.escape.as_deref(),
            Self::Flag => c.flag.as_deref(),
            Self::Operator => c.operator.as_deref(),
            Self::Redirect => c.redirect.as_deref(),
            Self::Variable => c.variable.as_deref(),
            Self::Number => c.number.as_deref(),
            Self::Glob => c.glob.as_deref(),
            Self::Url => c.url.as_deref(),
            Self::Comment => c.comment.as_deref(),
            Self::MatchingBracket => c.matching_bracket.as_deref(),
            Self::Path(code) => Some(code.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    External,
    Builtin,
    Function,
    Alias,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

pub trait HighlightEnv {
    fn is_valid_command(&self, word: &str) -> bool;

    fn classify_command(&self, word: &str) -> CommandKind {
        if self.is_valid_command(word) {
            CommandKind::External
        } else {
            CommandKind::Invalid
        }
    }

    fn resolve_alias(&self, _word: &str) -> Option<&str> {
        None
    }

    fn is_subcommand(&self, resolved_cmd: &str, word: &str) -> bool {
        builtin_subcommands(resolved_cmd).contains(&word)
    }

    fn is_nested_subcommand(&self, resolved_cmd: &str, sub: &str, word: &str) -> bool {
        builtin_nested_subcommands(resolved_cmd, sub).contains(&word)
    }

    fn classify_path(&self, word: &str) -> Option<String>;
}

/// Parsed `LS_COLORS` palette with underline codes stripped for clean inline readability.
#[derive(Debug, Clone)]
pub struct LsColors {
    pub dir: String,
    pub symlink: String,
    pub exec: String,
    pub extensions: Vec<(String, String)>,
}

impl Default for LsColors {
    fn default() -> Self {
        Self {
            dir: "01;34".to_string(),
            symlink: "01;36".to_string(),
            exec: "01;32".to_string(),
            extensions: Vec::new(),
        }
    }
}

impl LsColors {
    pub fn from_env_str(raw: &str) -> Self {
        let mut out = Self::default();
        for entry in raw.split(':') {
            let Some((key, val)) = entry.split_once('=') else {
                continue;
            };
            let cleaned = strip_underline_sgr(val);
            if cleaned.is_empty() {
                continue;
            }
            match key {
                "di" => out.dir = cleaned,
                "ln" => out.symlink = cleaned,
                "ex" => out.exec = cleaned,
                ext if ext.starts_with("*.") && ext.len() > 2 => {
                    out.extensions.push((ext[1..].to_string(), cleaned));
                }
                _ => {}
            }
        }
        out
    }

    pub fn style_for_fs_path(&self, token: &str, home: Option<&str>) -> Option<String> {
        if token.is_empty() || token == "-" {
            return None;
        }
        let expanded = expand_tilde(token, home);
        let meta = fs::symlink_metadata(&expanded).ok()?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            return (!self.symlink.is_empty()).then(|| self.symlink.clone());
        }
        if ft.is_dir() {
            return (!self.dir.is_empty()).then(|| self.dir.clone());
        }
        if let Some(name) = expanded.file_name().and_then(|n| n.to_str()) {
            for (suffix, sgr) in &self.extensions {
                if name.ends_with(suffix) {
                    return Some(sgr.clone());
                }
            }
        }
        if is_executable(&meta) && !self.exec.is_empty() {
            return Some(self.exec.clone());
        }
        None
    }
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

fn expand_tilde(token: &str, home: Option<&str>) -> PathBuf {
    if token == "~" || token.starts_with("~/") {
        let resolved_home = home
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        if let Some(mut base) = resolved_home {
            if let Some(rest) = token.strip_prefix("~/") {
                base.push(rest);
            }
            return base;
        }
    }
    PathBuf::from(token)
}

fn strip_underline_sgr(sgr: &str) -> String {
    let parts: Vec<&str> = sgr.split(';').filter(|p| !p.is_empty()).collect();
    let mut kept = Vec::with_capacity(parts.len());
    let mut idx = 0;
    while idx < parts.len() {
        let cur = parts[idx];
        if (cur == "38" || cur == "48") && idx + 1 < parts.len() {
            match parts[idx + 1] {
                "5" if idx + 2 < parts.len() => {
                    kept.extend_from_slice(&parts[idx..=idx + 2]);
                    idx += 3;
                    continue;
                }
                "2" if idx + 4 < parts.len() => {
                    kept.extend_from_slice(&parts[idx..=idx + 4]);
                    idx += 5;
                    continue;
                }
                _ => {}
            }
        }
        if cur != "4" && cur != "04" {
            kept.push(cur);
        }
        idx += 1;
    }
    kept.join(";")
}

/// Highlight `line` into non-overlapping byte spans covering `0..line.len()`.
pub fn highlight_line(line: &str, cursor_byte: Option<usize>, env: &dyn HighlightEnv) -> Vec<Span> {
    if line.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut brackets: Vec<(usize, u8)> = Vec::new();
    let mut saw_case = false;

    highlight_range(
        line,
        0..line.len(),
        env,
        &mut brackets,
        &mut saw_case,
        0,
        &mut spans,
    );

    let analysis = analyze_brackets(&brackets);
    for (idx, ch) in analysis.unmatched {
        if saw_case && ch == b')' {
            continue;
        }
        spans = overlay_single_byte(spans, idx, &Style::Error);
    }

    if let Some(cursor) = cursor_byte
        && let Some((open_idx, close_idx)) = find_matching_pair(&analysis.pairs, &brackets, cursor)
    {
        spans = overlay_single_byte(spans, open_idx, &Style::MatchingBracket);
        spans = overlay_single_byte(spans, close_idx, &Style::MatchingBracket);
    }

    merge_adjacent(spans)
}

#[derive(Debug, Default)]
struct SegmentCmd {
    root: Option<String>,
    sub: Option<String>,
    done: bool,
}

impl SegmentCmd {
    fn from_command(word: &str, alias_value: Option<&str>) -> Self {
        let Some(raw_alias) = alias_value else {
            return Self {
                root: Some(word.to_string()),
                sub: None,
                done: false,
            };
        };
        let mut parts = raw_alias
            .split_whitespace()
            .skip_while(|tok| is_env_assignment(tok) || is_wrapper_command(tok));
        let Some(root) = parts.next() else {
            return Self {
                root: Some(word.to_string()),
                sub: None,
                done: false,
            };
        };
        let non_flags: Vec<&str> = parts
            .filter(|tok| !tok.starts_with('-') && !tok.contains('='))
            .collect();
        match non_flags.as_slice() {
            [] => Self {
                root: Some(root.to_string()),
                sub: None,
                done: false,
            },
            [sub1] => Self {
                root: Some(root.to_string()),
                sub: Some((*sub1).to_string()),
                done: false,
            },
            [sub1, ..] => Self {
                root: Some(root.to_string()),
                sub: Some((*sub1).to_string()),
                done: true,
            },
        }
    }
}

const MAX_NESTING_DEPTH: u8 = 8;

#[allow(clippy::too_many_lines)]
fn highlight_range(
    line: &str,
    range: Range<usize>,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
) {
    if range.is_empty() {
        return;
    }
    if depth >= MAX_NESTING_DEPTH {
        spans.push(Span {
            range,
            style: Style::Plain,
        });
        return;
    }

    let bytes = line.as_bytes();
    let end = range.end;
    let mut pos = range.start;
    let mut expect_cmd = true;
    let mut in_wrapper = false;
    let mut seg_cmd = SegmentCmd::default();

    while pos < end {
        let b = bytes[pos];

        if matches!(b, b' ' | b'\t') {
            let start = pos;
            while pos < end && matches!(bytes[pos], b' ' | b'\t') {
                pos += 1;
            }
            spans.push(Span {
                range: start..pos,
                style: Style::Plain,
            });
            continue;
        }

        if b == b'#'
            && (pos == range.start
                || matches!(bytes[pos - 1], b' ' | b'\t' | b';' | b'|' | b'&' | b'('))
        {
            spans.push(Span {
                range: pos..end,
                style: Style::Comment,
            });
            break;
        }

        // Process substitution `<(...)` / `>(...)`.
        if matches!(b, b'<' | b'>') && pos + 1 < end && bytes[pos + 1] == b'(' {
            pos = emit_subst_block(line, pos, end, env, brackets, saw_case, depth, spans, true);
            expect_cmd = false;
            in_wrapper = false;
            continue;
        }

        if let Some((op_end, style, resets_cmd)) = scan_operator_or_redirect(bytes, pos, end) {
            if op_end - pos == 1 && is_bracket_byte(b) {
                brackets.push((pos, b));
            }
            spans.push(Span {
                range: pos..op_end,
                style,
            });
            if resets_cmd {
                expect_cmd = true;
                in_wrapper = false;
                seg_cmd = SegmentCmd::default();
            }
            pos = op_end;
            continue;
        }

        if let Some(q_end) = scan_standalone_quoted(bytes, pos, end) {
            emit_quoted_spans(line, pos..q_end, env, brackets, saw_case, depth, spans);
            expect_cmd = false;
            in_wrapper = false;
            pos = q_end;
            continue;
        }

        let start = pos;
        pos = scan_word(bytes, start, end, brackets);
        let word = &line[start..pos];

        if expect_cmd {
            if is_env_assignment(word) {
                if let Some(eq_rel) = word.find('=') {
                    spans.push(Span {
                        range: start..start + eq_rel,
                        style: Style::Variable,
                    });
                    spans.push(Span {
                        range: start + eq_rel..start + eq_rel + 1,
                        style: Style::Operator,
                    });
                    emit_arg_value_spans(
                        line,
                        start + eq_rel + 1..pos,
                        env,
                        brackets,
                        saw_case,
                        depth,
                        spans,
                    );
                }
                continue;
            }

            if in_wrapper && word.starts_with('-') && word.len() > 1 {
                emit_flag_spans(line, start..pos, env, brackets, saw_case, depth, spans);
                continue;
            }

            if is_wrapper_command(word) && env.is_valid_command(word) {
                in_wrapper = true;
                spans.push(Span {
                    range: start..pos,
                    style: Style::Wrapper,
                });
                continue;
            }

            in_wrapper = false;
            if is_chain_keyword(word) {
                spans.push(Span {
                    range: start..pos,
                    style: Style::Keyword,
                });
                expect_cmd = true;
                seg_cmd = SegmentCmd::default();
                continue;
            }

            expect_cmd = false;
            if is_shell_keyword(word) {
                if word == "case" {
                    *saw_case = true;
                }
                spans.push(Span {
                    range: start..pos,
                    style: Style::Keyword,
                });
                continue;
            }

            let style = classify_command_word(word, env, &mut seg_cmd);
            spans.push(Span {
                range: start..pos,
                style,
            });
            continue;
        }

        // Argument position.
        if word.starts_with('-') && word.len() > 1 {
            emit_flag_spans(line, start..pos, env, brackets, saw_case, depth, spans);
            continue;
        }

        if !seg_cmd.done
            && is_plain_subcommand_token(word)
            && let Some(ref root) = seg_cmd.root
        {
            if seg_cmd.sub.is_none() && env.is_subcommand(root, word) {
                seg_cmd.sub = Some(word.to_string());
                spans.push(Span {
                    range: start..pos,
                    style: Style::Subcommand,
                });
                continue;
            }
            if let Some(ref sub) = seg_cmd.sub
                && env.is_nested_subcommand(root, sub, word)
            {
                seg_cmd.done = true;
                spans.push(Span {
                    range: start..pos,
                    style: Style::Subcommand,
                });
                continue;
            }
        }

        emit_arg_value_spans(line, start..pos, env, brackets, saw_case, depth, spans);
    }
}

fn classify_command_word(word: &str, env: &dyn HighlightEnv, seg_cmd: &mut SegmentCmd) -> Style {
    if word.contains('\\') {
        let unescaped = unescape_backslashes(word);
        let kind = env.classify_command(&unescaped);
        return match kind {
            // Backslash-escaping a command bypasses Bash aliases.
            CommandKind::Alias | CommandKind::External => {
                *seg_cmd = SegmentCmd::from_command(&unescaped, None);
                Style::ValidCommand
            }
            CommandKind::Builtin | CommandKind::Function => {
                *seg_cmd = SegmentCmd::from_command(&unescaped, None);
                Style::Builtin
            }
            CommandKind::Invalid => {
                *seg_cmd = SegmentCmd::default();
                Style::InvalidCommand
            }
        };
    }

    match env.classify_command(word) {
        CommandKind::Alias => {
            *seg_cmd = SegmentCmd::from_command(word, env.resolve_alias(word));
            Style::Alias
        }
        CommandKind::Builtin | CommandKind::Function => {
            *seg_cmd = SegmentCmd::from_command(word, None);
            Style::Builtin
        }
        CommandKind::External => {
            *seg_cmd = SegmentCmd::from_command(word, None);
            Style::ValidCommand
        }
        CommandKind::Invalid => {
            *seg_cmd = SegmentCmd::default();
            Style::InvalidCommand
        }
    }
}

fn unescape_backslashes(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_plain_subcommand_token(word: &str) -> bool {
    !word.is_empty() && !word.contains(['/', '=', '$', '\'', '"', '\\', '*', '?', '(', ')'])
}

fn emit_flag_spans(
    line: &str,
    range: Range<usize>,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
) {
    let word = &line[range.clone()];
    if let Some(eq_rel) = word.find('=') {
        let eq_abs = range.start + eq_rel;
        spans.push(Span {
            range: range.start..eq_abs,
            style: Style::Flag,
        });
        spans.push(Span {
            range: eq_abs..eq_abs + 1,
            style: Style::Operator,
        });
        emit_arg_value_spans(
            line,
            eq_abs + 1..range.end,
            env,
            brackets,
            saw_case,
            depth,
            spans,
        );
    } else {
        spans.push(Span {
            range,
            style: Style::Flag,
        });
    }
}

fn emit_arg_value_spans(
    line: &str,
    range: Range<usize>,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
) {
    if range.is_empty() {
        return;
    }
    let bytes = line.as_bytes();
    let word = &line[range.clone()];

    // Check if the entire argument is a single quoted literal.
    if let Some(q_end) = scan_standalone_quoted(bytes, range.start, range.end)
        && q_end == range.end
    {
        emit_quoted_spans(line, range, env, brackets, saw_case, depth, spans);
        return;
    }

    // Check for composite tokens containing quotes, escapes, or `$` expansions.
    if word.contains(['\'', '"', '$', '\\']) {
        emit_composite_word_spans(line, range, env, brackets, saw_case, depth, spans);
        return;
    }

    let style = classify_atomic_arg(word, env);
    spans.push(Span { range, style });
}

fn classify_atomic_arg(word: &str, env: &dyn HighlightEnv) -> Style {
    if is_url(word) {
        return Style::Url;
    }
    if let Some(code) = env.classify_path(word) {
        return Style::Path(code);
    }
    if is_glob(word) {
        return Style::Glob;
    }
    if is_number(word) {
        return Style::Number;
    }
    Style::Plain
}

fn emit_composite_word_spans(
    line: &str,
    range: Range<usize>,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
) {
    let bytes = line.as_bytes();
    let end = range.end;
    let mut pos = range.start;
    let mut plain_start = pos;

    let flush_plain = |plain_start: &mut usize, cur: usize, spans: &mut Vec<Span>| {
        if cur > *plain_start {
            spans.push(Span {
                range: *plain_start..cur,
                style: Style::Plain,
            });
            *plain_start = cur;
        }
    };

    while pos < end {
        let b = bytes[pos];
        if b == b'\\' {
            flush_plain(&mut plain_start, pos, spans);
            let esc_end = (pos + 2).min(end);
            spans.push(Span {
                range: pos..esc_end,
                style: Style::StringEscape,
            });
            pos = esc_end;
            plain_start = pos;
            continue;
        }
        if b == b'\'' || b == b'"' || (b == b'$' && pos + 1 < end && bytes[pos + 1] == b'\'') {
            flush_plain(&mut plain_start, pos, spans);
            let q_end = if b == b'\'' {
                scan_single_quote(bytes, pos, end)
            } else if b == b'"' {
                scan_double_quote(bytes, pos, end)
            } else {
                scan_ansi_c_quote(bytes, pos, end)
            };
            emit_quoted_spans(line, pos..q_end, env, brackets, saw_case, depth, spans);
            pos = q_end;
            plain_start = pos;
            continue;
        }
        if b == b'$' && pos + 1 < end && bytes[pos + 1] == b'(' {
            flush_plain(&mut plain_start, pos, spans);
            pos = emit_subst_block(line, pos, end, env, brackets, saw_case, depth, spans, false);
            plain_start = pos;
            continue;
        }
        if b == b'$'
            && let Some((var_end, is_error)) = scan_variable_ref(bytes, pos, end)
        {
            flush_plain(&mut plain_start, pos, spans);
            if is_error {
                spans.push(Span {
                    range: pos..(pos + 2).min(var_end),
                    style: Style::Error,
                });
                if pos + 2 < var_end {
                    spans.push(Span {
                        range: pos + 2..var_end,
                        style: Style::Variable,
                    });
                }
            } else {
                spans.push(Span {
                    range: pos..var_end,
                    style: Style::Variable,
                });
            }
            pos = var_end;
            plain_start = pos;
            continue;
        }
        pos += 1;
    }

    flush_plain(&mut plain_start, end, spans);
}

#[allow(clippy::too_many_arguments)]
fn emit_subst_block(
    line: &str,
    pos: usize,
    end: usize,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
    record_outer_brackets: bool,
) -> usize {
    let bytes = line.as_bytes();
    let close_opt = find_matching_paren(bytes, pos + 1, end);
    if let Some(close) = close_opt {
        if record_outer_brackets {
            brackets.push((pos + 1, b'('));
        }
        spans.push(Span {
            range: pos..pos + 2,
            style: Style::Operator,
        });
        highlight_range(
            line,
            pos + 2..close,
            env,
            brackets,
            saw_case,
            depth + 1,
            spans,
        );
        if record_outer_brackets {
            brackets.push((close, b')'));
        }
        spans.push(Span {
            range: close..close + 1,
            style: Style::Operator,
        });
        close + 1
    } else {
        spans.push(Span {
            range: pos..pos + 1,
            style: Style::Operator,
        });
        spans.push(Span {
            range: pos + 1..pos + 2,
            style: Style::Error,
        });
        highlight_range(
            line,
            pos + 2..end,
            env,
            brackets,
            saw_case,
            depth + 1,
            spans,
        );
        end
    }
}

fn find_matching_paren(bytes: &[u8], open_paren: usize, end: usize) -> Option<usize> {
    let mut i = open_paren + 1;
    let mut paren_depth = 1usize;
    while i < end {
        let b = bytes[i];
        match b {
            b'\\' => i = (i + 2).min(end),
            b'\'' => i = scan_single_quote(bytes, i, end),
            b'"' => i = scan_double_quote(bytes, i, end),
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn emit_quoted_spans(
    line: &str,
    range: Range<usize>,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
) {
    let bytes = line.as_bytes();
    let start = range.start;
    let end = range.end;
    if start >= end {
        return;
    }

    if bytes[start] == b'\'' {
        emit_single_quoted_spans(bytes, range, spans);
    } else if bytes[start] == b'$' && start + 1 < end && bytes[start + 1] == b'\'' {
        emit_ansi_c_quoted_spans(bytes, range, spans);
    } else {
        emit_double_quoted_spans(line, range, env, brackets, saw_case, depth, spans);
    }
}

fn emit_single_quoted_spans(bytes: &[u8], range: Range<usize>, spans: &mut Vec<Span>) {
    let start = range.start;
    let end = range.end;
    let closed = end > start + 1 && bytes[end - 1] == b'\'';
    if closed {
        spans.push(Span {
            range,
            style: Style::String,
        });
    } else {
        spans.push(Span {
            range: start..start + 1,
            style: Style::Error,
        });
        if start + 1 < end {
            spans.push(Span {
                range: start + 1..end,
                style: Style::String,
            });
        }
    }
}

fn emit_ansi_c_quoted_spans(bytes: &[u8], range: Range<usize>, spans: &mut Vec<Span>) {
    let start = range.start;
    let end = range.end;
    let closed =
        end > start + 2 && bytes[end - 1] == b'\'' && !is_escaped_at(bytes, start + 2, end - 1);
    let open_end = start + 2;
    spans.push(Span {
        range: start..open_end,
        style: if closed { Style::String } else { Style::Error },
    });
    let body_end = if closed { end - 1 } else { end };
    let mut i = open_end;
    let mut seg_start = i;
    while i < body_end {
        if bytes[i] == b'\\' && i + 1 < body_end {
            if i > seg_start {
                spans.push(Span {
                    range: seg_start..i,
                    style: Style::String,
                });
            }
            let esc_end = (i + 2).min(body_end);
            spans.push(Span {
                range: i..esc_end,
                style: Style::StringEscape,
            });
            i = esc_end;
            seg_start = i;
        } else {
            i += 1;
        }
    }
    if body_end > seg_start {
        spans.push(Span {
            range: seg_start..body_end,
            style: Style::String,
        });
    }
    if closed {
        spans.push(Span {
            range: body_end..end,
            style: Style::String,
        });
    }
}

fn emit_double_quoted_spans(
    line: &str,
    range: Range<usize>,
    env: &dyn HighlightEnv,
    brackets: &mut Vec<(usize, u8)>,
    saw_case: &mut bool,
    depth: u8,
    spans: &mut Vec<Span>,
) {
    let bytes = line.as_bytes();
    let start = range.start;
    let end = range.end;
    let closed =
        end > start + 1 && bytes[end - 1] == b'"' && !is_escaped_at(bytes, start + 1, end - 1);
    spans.push(Span {
        range: start..start + 1,
        style: if closed { Style::String } else { Style::Error },
    });

    let body_end = if closed { end - 1 } else { end };
    let mut i = start + 1;
    let mut str_start = i;

    let flush_str = |str_start: &mut usize, cur: usize, spans: &mut Vec<Span>| {
        if cur > *str_start {
            spans.push(Span {
                range: *str_start..cur,
                style: Style::String,
            });
            *str_start = cur;
        }
    };

    while i < body_end {
        let b = bytes[i];
        if b == b'\\' && i + 1 < body_end {
            let next = bytes[i + 1];
            if matches!(next, b'"' | b'\\' | b'$' | b'`' | b'n' | b'r' | b't' | b'0') {
                flush_str(&mut str_start, i, spans);
                spans.push(Span {
                    range: i..i + 2,
                    style: Style::StringEscape,
                });
                i += 2;
                str_start = i;
                continue;
            }
            i += 2;
            continue;
        }
        if b == b'$' && i + 1 < body_end && bytes[i + 1] == b'(' {
            flush_str(&mut str_start, i, spans);
            i = emit_subst_block(
                line, i, body_end, env, brackets, saw_case, depth, spans, false,
            );
            str_start = i;
            continue;
        }
        if b == b'$'
            && let Some((var_end, is_error)) = scan_variable_ref(bytes, i, body_end)
        {
            flush_str(&mut str_start, i, spans);
            if is_error {
                spans.push(Span {
                    range: i..(i + 2).min(var_end),
                    style: Style::Error,
                });
                if i + 2 < var_end {
                    spans.push(Span {
                        range: i + 2..var_end,
                        style: Style::Variable,
                    });
                }
            } else {
                spans.push(Span {
                    range: i..var_end,
                    style: Style::Variable,
                });
            }
            i = var_end;
            str_start = i;
            continue;
        }
        i += 1;
    }

    flush_str(&mut str_start, body_end, spans);
    if closed {
        spans.push(Span {
            range: body_end..end,
            style: Style::String,
        });
    }
}

fn is_escaped_at(bytes: &[u8], body_start: usize, idx: usize) -> bool {
    let mut backslashes = 0usize;
    let mut j = idx;
    while j > body_start && bytes[j - 1] == b'\\' {
        backslashes += 1;
        j -= 1;
    }
    backslashes % 2 == 1
}

/// Scan `$VAR`, `${...}`, or special shell variables (`$?`, `$1`, `$@`, etc.).
/// Returns `(end_byte, is_unclosed_brace_error)`.
fn scan_variable_ref(bytes: &[u8], pos: usize, end: usize) -> Option<(usize, bool)> {
    if pos + 1 >= end || bytes[pos] != b'$' {
        return None;
    }
    let next = bytes[pos + 1];
    if next == b'{' {
        let mut i = pos + 2;
        let mut depth = 1usize;
        while i < end {
            match bytes[i] {
                b'\\' => i = (i + 2).min(end),
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    i += 1;
                    if depth == 0 {
                        return Some((i, false));
                    }
                }
                _ => i += 1,
            }
        }
        return Some((end, true));
    }
    if next.is_ascii_alphabetic() || next == b'_' {
        let mut i = pos + 2;
        while i < end && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        return Some((i, false));
    }
    if next.is_ascii_digit() || matches!(next, b'?' | b'!' | b'$' | b'#' | b'@' | b'*' | b'-') {
        return Some((pos + 2, false));
    }
    None
}

fn scan_operator_or_redirect(bytes: &[u8], pos: usize, end: usize) -> Option<(usize, Style, bool)> {
    let b = bytes[pos];

    // Numeric fd prefix directly preceding > or < (e.g. 2>&1, 2>/dev/null).
    if b.is_ascii_digit() {
        let mut d = pos;
        while d < end && bytes[d].is_ascii_digit() {
            d += 1;
        }
        if d < end && matches!(bytes[d], b'>' | b'<') {
            return Some((scan_redir_tail(bytes, d, end), Style::Redirect, false));
        }
    }

    match b {
        b'|' => {
            if pos + 1 < end && matches!(bytes[pos + 1], b'|' | b'&') {
                Some((pos + 2, Style::Operator, true))
            } else {
                Some((pos + 1, Style::Operator, true))
            }
        }
        b'&' => {
            if pos + 1 < end && bytes[pos + 1] == b'&' {
                Some((pos + 2, Style::Operator, true))
            } else if pos + 1 < end && bytes[pos + 1] == b'>' {
                Some((scan_redir_tail(bytes, pos + 1, end), Style::Redirect, false))
            } else {
                Some((pos + 1, Style::Operator, true))
            }
        }
        b';' => {
            if pos + 1 < end && bytes[pos + 1] == b';' {
                Some((pos + 2, Style::Operator, true))
            } else {
                Some((pos + 1, Style::Operator, true))
            }
        }
        b'(' => Some((pos + 1, Style::Operator, true)),
        b')' => Some((pos + 1, Style::Operator, false)),
        b'>' | b'<' => Some((scan_redir_tail(bytes, pos, end), Style::Redirect, false)),
        _ => None,
    }
}

fn scan_redir_tail(bytes: &[u8], pos: usize, limit: usize) -> usize {
    let ch = bytes[pos];
    let mut end = pos + 1;
    if end < limit && bytes[end] == ch {
        end += 1;
        // Handle `<<<` here-string.
        if ch == b'<' && end < limit && bytes[end] == b'<' {
            end += 1;
        }
    } else if end < limit && bytes[end] == b'&' {
        end += 1;
        while end < limit && (bytes[end].is_ascii_digit() || bytes[end] == b'-') {
            end += 1;
        }
    }
    end
}

fn scan_standalone_quoted(bytes: &[u8], pos: usize, limit: usize) -> Option<usize> {
    let end = if bytes[pos] == b'\'' {
        scan_single_quote(bytes, pos, limit)
    } else if bytes[pos] == b'"' {
        scan_double_quote(bytes, pos, limit)
    } else if bytes[pos] == b'$' && pos + 1 < limit && bytes[pos + 1] == b'\'' {
        scan_ansi_c_quote(bytes, pos, limit)
    } else {
        return None;
    };

    if end == limit || is_word_break(bytes[end]) {
        Some(end)
    } else {
        None
    }
}

fn scan_single_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

fn scan_ansi_c_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 2;
    while i < limit {
        if bytes[i] == b'\\' {
            i = (i + 2).min(limit);
            continue;
        }
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

fn scan_double_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'\\' {
            i = (i + 2).min(limit);
            continue;
        }
        if bytes[i] == b'"' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

fn scan_word(bytes: &[u8], start: usize, limit: usize, brackets: &mut Vec<(usize, u8)>) -> usize {
    let mut i = start;
    while i < limit {
        let b = bytes[i];
        if is_word_break(b) {
            break;
        }
        if b == b'\\' {
            i = (i + 2).min(limit);
            continue;
        }
        if b == b'\'' {
            i = scan_single_quote(bytes, i, limit);
            continue;
        }
        if b == b'"' {
            i = scan_double_quote(bytes, i, limit);
            continue;
        }
        if b == b'$' && i + 1 < limit && bytes[i + 1] == b'\'' {
            i = scan_ansi_c_quote(bytes, i, limit);
            continue;
        }
        if b == b'$' && i + 1 < limit && bytes[i + 1] == b'(' {
            if let Some(close) = find_matching_paren(bytes, i + 1, limit) {
                i = close + 1;
                continue;
            }
            return limit;
        }
        if is_bracket_byte(b) {
            brackets.push((i, b));
        }
        i += 1;
    }
    i
}

fn is_url(word: &str) -> bool {
    const SCHEMES: [&str; 9] = [
        "https://", "http://", "oci://", "ssh://", "s3://", "ftp://", "ws://", "wss://", "file://",
    ];
    if SCHEMES
        .iter()
        .any(|s| word.starts_with(s) && word.len() > s.len())
    {
        return true;
    }
    if let Some(rest) = word.strip_prefix("git@")
        && let Some((host, path)) = rest.split_once(':')
    {
        return !host.is_empty() && !path.is_empty();
    }
    false
}

fn is_glob(word: &str) -> bool {
    word.contains('*') || word.contains('?')
}

fn is_number(word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    if let Some(hex) = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(oct) = word.strip_prefix("0o").or_else(|| word.strip_prefix("0O")) {
        return !oct.is_empty() && oct.bytes().all(|b| matches!(b, b'0'..=b'7'));
    }
    let digits = word.strip_prefix('+').unwrap_or(word);
    if digits.is_empty() {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for b in digits.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit
}

fn is_word_break(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'|' | b'&' | b';' | b'(' | b')' | b'<' | b'>'
    )
}

fn is_bracket_byte(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}')
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_wrapper_command(word: &str) -> bool {
    matches!(
        word,
        "sudo" | "command" | "builtin" | "exec" | "env" | "nohup" | "time" | "nice"
    )
}

fn is_chain_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "elif" | "else" | "then" | "while" | "until" | "do" | "!"
    )
}

fn is_shell_keyword(word: &str) -> bool {
    matches!(
        word,
        "fi" | "for"
            | "in"
            | "done"
            | "case"
            | "esac"
            | "select"
            | "function"
            | "[["
            | "]]"
            | "{"
            | "}"
    )
}

struct BracketAnalysis {
    pairs: Vec<(usize, usize)>,
    unmatched: Vec<(usize, u8)>,
}

fn analyze_brackets(brackets: &[(usize, u8)]) -> BracketAnalysis {
    let mut stack: Vec<(usize, u8)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut unmatched: Vec<(usize, u8)> = Vec::new();

    for &(idx, ch) in brackets {
        match ch {
            b'(' | b'[' | b'{' => stack.push((idx, ch)),
            b')' | b']' | b'}' => {
                let want = match ch {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if let Some(&(open_idx, open_ch)) = stack.last()
                    && open_ch == want
                {
                    stack.pop();
                    pairs.push((open_idx, idx));
                } else {
                    unmatched.push((idx, ch));
                }
            }
            _ => {}
        }
    }

    unmatched.extend(stack);
    BracketAnalysis { pairs, unmatched }
}

fn find_matching_pair(
    pairs: &[(usize, usize)],
    brackets: &[(usize, u8)],
    cursor: usize,
) -> Option<(usize, usize)> {
    let target_pos = if brackets.iter().any(|&(idx, _)| idx == cursor) {
        cursor
    } else if cursor > 0 && brackets.iter().any(|&(idx, _)| idx == cursor - 1) {
        cursor - 1
    } else {
        return None;
    };

    pairs
        .iter()
        .copied()
        .find(|&(open, close)| open == target_pos || close == target_pos)
}

fn overlay_single_byte(spans: Vec<Span>, idx: usize, style: &Style) -> Vec<Span> {
    let mut out = Vec::with_capacity(spans.len() + 2);
    for span in spans {
        if idx < span.range.start || idx >= span.range.end {
            out.push(span);
            continue;
        }
        if span.range.start < idx {
            out.push(Span {
                range: span.range.start..idx,
                style: span.style.clone(),
            });
        }
        out.push(Span {
            range: idx..idx + 1,
            style: style.clone(),
        });
        if idx + 1 < span.range.end {
            out.push(Span {
                range: idx + 1..span.range.end,
                style: span.style,
            });
        }
    }
    out
}

fn merge_adjacent(spans: Vec<Span>) -> Vec<Span> {
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        if span.range.is_empty() {
            continue;
        }
        if let Some(prev) = merged.last_mut()
            && prev.range.end == span.range.start
            && prev.style == span.style
        {
            prev.range.end = span.range.end;
            continue;
        }
        merged.push(span);
    }
    merged
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use std::collections::HashSet;

    use super::*;

    struct MockEnv {
        cmds: HashSet<&'static str>,
        paths: HashSet<&'static str>,
    }

    impl HighlightEnv for MockEnv {
        fn is_valid_command(&self, word: &str) -> bool {
            self.cmds.contains(word)
        }

        fn classify_path(&self, word: &str) -> Option<String> {
            self.paths.contains(word).then(|| "01;34".to_string())
        }
    }

    fn style_at<'a>(spans: &'a [Span], line: &str, needle: &str) -> &'a Style {
        let idx = line.find(needle).expect("needle in line");
        &spans
            .iter()
            .find(|s| s.range.start <= idx && idx < s.range.end)
            .expect("span covering needle")
            .style
    }

    #[test]
    fn highlights_commands_wrappers_pipes_flags_strings_vars_and_paths() {
        let env = MockEnv {
            cmds: HashSet::from(["sudo", "kubectl", "jq"]),
            paths: HashSet::from(["manifests/app.yaml"]),
        };
        let line =
            "FOO=1 sudo -E kubectl apply -f manifests/app.yaml | bogus --raw \"$HOME/x\" # note";
        let spans = highlight_line(line, None, &env);

        // Spans partition the entire line seamlessly.
        assert_eq!(spans.first().map(|s| s.range.start), Some(0));
        assert_eq!(spans.last().map(|s| s.range.end), Some(line.len()));

        assert_eq!(style_at(&spans, line, "FOO=1"), &Style::Variable);
        assert_eq!(style_at(&spans, line, "sudo"), &Style::Wrapper);
        assert_eq!(style_at(&spans, line, "-E"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "kubectl"), &Style::ValidCommand);
        assert_eq!(style_at(&spans, line, "-f"), &Style::Flag);
        assert_eq!(
            style_at(&spans, line, "manifests/app.yaml"),
            &Style::Path("01;34".to_string())
        );
        assert_eq!(style_at(&spans, line, "|"), &Style::Operator);
        assert_eq!(style_at(&spans, line, "bogus"), &Style::InvalidCommand);
        assert_eq!(style_at(&spans, line, "--raw"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "\"$HOME/x\""), &Style::String);
        assert_eq!(style_at(&spans, line, "# note"), &Style::Comment);
    }

    #[test]
    fn highlights_matching_unquoted_brackets_at_or_just_before_cursor() {
        let env = MockEnv {
            cmds: HashSet::from(["echo"]),
            paths: HashSet::new(),
        };
        let line = "echo (foo [bar] '(ignore)')";
        let open_paren = line.find('(').expect("open");
        let close_paren = line.rfind(')').expect("close");

        // Cursor right after closing ')' highlights both '(' and ')'.
        let spans = highlight_line(line, Some(close_paren + 1), &env);
        let at_open = spans
            .iter()
            .find(|s| s.range == (open_paren..open_paren + 1))
            .map(|s| &s.style);
        let at_close = spans
            .iter()
            .find(|s| s.range == (close_paren..close_paren + 1))
            .map(|s| &s.style);
        assert_eq!(at_open, Some(&Style::MatchingBracket));
        assert_eq!(at_close, Some(&Style::MatchingBracket));
    }

    #[test]
    fn ls_colors_strips_underlines_and_classifies_real_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("configs");
        std::fs::create_dir(&sub).expect("mkdir");
        let rs_file = dir.path().join("main.rs");
        std::fs::write(&rs_file, "fn main() {}").expect("write");

        let ls = LsColors::from_env_str("di=01;04;34:*.rs=04;38;5;208:ex=01;32");
        assert_eq!(ls.dir, "01;34");
        assert_eq!(
            ls.style_for_fs_path(&sub.to_string_lossy(), None)
                .as_deref(),
            Some("01;34")
        );
        assert_eq!(
            ls.style_for_fs_path(&rs_file.to_string_lossy(), None)
                .as_deref(),
            Some("38;5;208")
        );
    }

    struct RichMockEnv {
        externals: HashSet<&'static str>,
        builtins: HashSet<&'static str>,
        aliases: std::collections::HashMap<&'static str, &'static str>,
        paths: HashSet<&'static str>,
    }

    impl HighlightEnv for RichMockEnv {
        fn is_valid_command(&self, word: &str) -> bool {
            self.externals.contains(word)
                || self.builtins.contains(word)
                || self.aliases.contains_key(word)
        }

        fn classify_command(&self, word: &str) -> CommandKind {
            if self.aliases.contains_key(word) {
                CommandKind::Alias
            } else if self.builtins.contains(word) {
                CommandKind::Builtin
            } else if self.externals.contains(word) {
                CommandKind::External
            } else {
                CommandKind::Invalid
            }
        }

        fn resolve_alias(&self, word: &str) -> Option<&str> {
            self.aliases.get(word).copied()
        }

        fn classify_path(&self, word: &str) -> Option<String> {
            self.paths.contains(word).then(|| "01;34".to_string())
        }
    }

    fn assert_contiguous_partition(spans: &[Span], line: &str) {
        if line.is_empty() {
            assert_eq!(spans, []);
            return;
        }
        assert_eq!(spans.first().map(|s| s.range.start), Some(0));
        assert_eq!(spans.last().map(|s| s.range.end), Some(line.len()));
        for pair in spans.windows(2) {
            assert_eq!(pair[0].range.end, pair[1].range.start);
            assert!(!pair[0].range.is_empty());
        }
    }

    fn style_at_offset(spans: &[Span], offset: usize) -> &Style {
        &spans
            .iter()
            .find(|s| s.range.start <= offset && offset < s.range.end)
            .expect("span covering offset")
            .style
    }

    #[test]
    fn distinguishes_command_kinds_and_subcommands_through_aliases_and_flags() {
        let env = RichMockEnv {
            externals: HashSet::from(["sudo", "kubectl", "git", "ls"]),
            builtins: HashSet::from(["echo", "export"]),
            aliases: std::collections::HashMap::from([
                ("k", "kubectl"),
                ("kg", "kubectl get"),
                ("ls", "ls --color=auto"),
            ]),
            paths: HashSet::new(),
        };

        let line = "if sudo k --context=prod get pods; then echo ok && \\ls; fi";
        let spans = highlight_line(line, None, &env);
        assert_contiguous_partition(&spans, line);

        assert_eq!(style_at(&spans, line, "if"), &Style::Keyword);
        assert_eq!(style_at(&spans, line, "sudo"), &Style::Wrapper);
        assert_eq!(style_at(&spans, line, "k "), &Style::Alias);
        assert_eq!(style_at(&spans, line, "--context"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "=prod"), &Style::Operator);
        assert_eq!(style_at(&spans, line, "get"), &Style::Subcommand);
        assert_eq!(style_at(&spans, line, "pods"), &Style::Subcommand);
        assert_eq!(style_at(&spans, line, "then"), &Style::Keyword);
        assert_eq!(style_at(&spans, line, "echo"), &Style::Builtin);
        assert_eq!(style_at(&spans, line, "\\ls"), &Style::ValidCommand);
        assert_eq!(style_at(&spans, line, "fi"), &Style::Keyword);

        let line2 = "kg pods";
        let spans2 = highlight_line(line2, None, &env);
        assert_contiguous_partition(&spans2, line2);
        assert_eq!(style_at(&spans2, line2, "kg"), &Style::Alias);
        assert_eq!(style_at(&spans2, line2, "pods"), &Style::Subcommand);
    }

    #[test]
    fn splits_compound_assignments_flags_double_quotes_and_substitutions() {
        let env = RichMockEnv {
            externals: HashSet::from(["curl", "git", "cat"]),
            builtins: HashSet::from(["echo"]),
            aliases: std::collections::HashMap::new(),
            paths: HashSet::from(["/tmp/a", "foo.txt"]),
        };

        let line = r#"DIR=/tmp/a curl --port=8080 --url=https://example.com/v1 "hi $USER\n $(echo 42)" <(cat foo.txt) *.rs 2>/tmp/a"#;
        let spans = highlight_line(line, None, &env);
        assert_contiguous_partition(&spans, line);

        assert_eq!(style_at(&spans, line, "DIR"), &Style::Variable);
        assert_eq!(style_at_offset(&spans, 3), &Style::Operator); // '=' in DIR=/tmp/a
        assert_eq!(
            style_at(&spans, line, "/tmp/a"),
            &Style::Path("01;34".to_string())
        );
        assert_eq!(style_at(&spans, line, "--port"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "8080"), &Style::Number);
        assert_eq!(
            style_at(&spans, line, "https://example.com/v1"),
            &Style::Url
        );
        assert_eq!(style_at(&spans, line, "$USER"), &Style::Variable);
        assert_eq!(style_at(&spans, line, r"\n"), &Style::StringEscape);
        assert_eq!(style_at(&spans, line, "echo"), &Style::Builtin);
        assert_eq!(style_at(&spans, line, "42"), &Style::Number);
        assert_eq!(style_at(&spans, line, "cat"), &Style::ValidCommand);
        assert_eq!(
            style_at(&spans, line, "foo.txt"),
            &Style::Path("01;34".to_string())
        );
        assert_eq!(style_at(&spans, line, "*.rs"), &Style::Glob);
        assert_eq!(style_at(&spans, line, "2>"), &Style::Redirect);
    }

    #[test]
    fn highlights_unclosed_quotes_and_unmatched_brackets_without_false_positives_in_case() {
        let env = RichMockEnv {
            externals: HashSet::new(),
            builtins: HashSet::from(["echo"]),
            aliases: std::collections::HashMap::new(),
            paths: HashSet::new(),
        };

        let unclosed = "echo \"hello $USER";
        let spans = highlight_line(unclosed, None, &env);
        assert_contiguous_partition(&spans, unclosed);
        assert_eq!(style_at_offset(&spans, 5), &Style::Error);
        assert_eq!(style_at(&spans, unclosed, "$USER"), &Style::Variable);

        let stray = "echo foo )";
        let spans2 = highlight_line(stray, None, &env);
        assert_contiguous_partition(&spans2, stray);
        assert_eq!(style_at_offset(&spans2, stray.len() - 1), &Style::Error);

        let case_line = "case $x in a) echo ok ;; esac";
        let spans3 = highlight_line(case_line, None, &env);
        assert_contiguous_partition(&spans3, case_line);
        let paren_idx = case_line.find(')').expect("case paren");
        assert_ne!(style_at_offset(&spans3, paren_idx), &Style::Error);
    }
}
