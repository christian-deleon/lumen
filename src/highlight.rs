//! Bash command-line lexer, `LS_COLORS` path classifier, and bracket matcher.

use std::fs;
use std::ops::Range;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Style {
    Plain,
    ValidCommand,
    InvalidCommand,
    String,
    Flag,
    Operator,
    Variable,
    Comment,
    MatchingBracket,
    Path(String),
}

impl Style {
    pub fn sgr(&self) -> Option<&str> {
        match self {
            Self::Plain => None,
            Self::ValidCommand => Some("32"),
            Self::InvalidCommand => Some("31"),
            Self::String => Some("33"),
            Self::Flag | Self::Variable => Some("36"),
            Self::Operator => Some("35"),
            Self::Comment => Some("38;5;242"),
            Self::MatchingBracket => Some("1;93"),
            Self::Path(code) => Some(code.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

pub trait HighlightEnv {
    fn is_valid_command(&self, word: &str) -> bool;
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
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut spans = Vec::new();
    let mut brackets: Vec<(usize, u8)> = Vec::new();

    let mut pos = 0usize;
    let mut expect_cmd = true;
    let mut in_wrapper = false;

    while pos < len {
        let b = bytes[pos];

        if matches!(b, b' ' | b'\t') {
            let start = pos;
            while pos < len && matches!(bytes[pos], b' ' | b'\t') {
                pos += 1;
            }
            spans.push(Span {
                range: start..pos,
                style: Style::Plain,
            });
            continue;
        }

        if b == b'#'
            && (pos == 0 || matches!(bytes[pos - 1], b' ' | b'\t' | b';' | b'|' | b'&' | b'('))
        {
            spans.push(Span {
                range: pos..len,
                style: Style::Comment,
            });
            break;
        }

        if let Some((op_end, resets_cmd)) = scan_operator(bytes, pos) {
            if op_end - pos == 1 && is_bracket_byte(b) {
                brackets.push((pos, b));
            }
            spans.push(Span {
                range: pos..op_end,
                style: Style::Operator,
            });
            if resets_cmd {
                expect_cmd = true;
                in_wrapper = false;
            }
            pos = op_end;
            continue;
        }

        if let Some(q_end) = scan_standalone_quoted(bytes, pos) {
            spans.push(Span {
                range: pos..q_end,
                style: Style::String,
            });
            expect_cmd = false;
            in_wrapper = false;
            pos = q_end;
            continue;
        }

        let start = pos;
        pos = scan_word(bytes, start, &mut brackets);
        let word = &line[start..pos];

        let style = classify_word(word, &mut expect_cmd, &mut in_wrapper, env);
        spans.push(Span {
            range: start..pos,
            style,
        });
    }

    if let Some(cursor) = cursor_byte
        && let Some((open_idx, close_idx)) = find_matching_brackets(&brackets, cursor)
    {
        spans = overlay_single_byte(spans, open_idx, &Style::MatchingBracket);
        spans = overlay_single_byte(spans, close_idx, &Style::MatchingBracket);
    }

    merge_adjacent(spans)
}

fn classify_word(
    word: &str,
    expect_cmd: &mut bool,
    in_wrapper: &mut bool,
    env: &dyn HighlightEnv,
) -> Style {
    if *expect_cmd && is_env_assignment(word) {
        return Style::Variable;
    }

    if *expect_cmd {
        if *in_wrapper && word.starts_with('-') && word.len() > 1 {
            return Style::Flag;
        }
        if is_wrapper_command(word) && env.is_valid_command(word) {
            *in_wrapper = true;
            return Style::ValidCommand;
        }
        *in_wrapper = false;
        if is_chain_keyword(word) {
            *expect_cmd = true;
            return Style::ValidCommand;
        }
        *expect_cmd = false;
        if is_shell_keyword(word) || env.is_valid_command(word) {
            return Style::ValidCommand;
        }
        return Style::InvalidCommand;
    }

    if word.starts_with('-') && word.len() > 1 {
        return Style::Flag;
    }
    if word.starts_with('$') {
        return Style::Variable;
    }
    if (word.starts_with('"') || word.starts_with('\'')) && word.len() >= 2 {
        return Style::String;
    }
    if let Some(code) = env.classify_path(word) {
        return Style::Path(code);
    }
    Style::Plain
}

fn scan_operator(bytes: &[u8], pos: usize) -> Option<(usize, bool)> {
    let len = bytes.len();
    let b = bytes[pos];

    // Numeric fd prefix directly preceding > or < (e.g. 2>&1, 2>/dev/null).
    if b.is_ascii_digit() {
        let mut d = pos;
        while d < len && bytes[d].is_ascii_digit() {
            d += 1;
        }
        if d < len && matches!(bytes[d], b'>' | b'<') {
            return Some((scan_redir_tail(bytes, d), false));
        }
    }

    match b {
        b'|' => {
            if pos + 1 < len && matches!(bytes[pos + 1], b'|' | b'&') {
                Some((pos + 2, true))
            } else {
                Some((pos + 1, true))
            }
        }
        b'&' => {
            if pos + 1 < len && bytes[pos + 1] == b'&' {
                Some((pos + 2, true))
            } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                Some((scan_redir_tail(bytes, pos + 1), false))
            } else {
                Some((pos + 1, true))
            }
        }
        b';' => {
            if pos + 1 < len && bytes[pos + 1] == b';' {
                Some((pos + 2, true))
            } else {
                Some((pos + 1, true))
            }
        }
        b'(' => Some((pos + 1, true)),
        b')' => Some((pos + 1, false)),
        b'>' | b'<' => Some((scan_redir_tail(bytes, pos), false)),
        _ => None,
    }
}

fn scan_redir_tail(bytes: &[u8], pos: usize) -> usize {
    let len = bytes.len();
    let ch = bytes[pos];
    let mut end = pos + 1;
    if end < len && bytes[end] == ch {
        end += 1;
    } else if end < len && bytes[end] == b'&' {
        end += 1;
        while end < len && (bytes[end].is_ascii_digit() || bytes[end] == b'-') {
            end += 1;
        }
    }
    end
}

fn scan_standalone_quoted(bytes: &[u8], pos: usize) -> Option<usize> {
    let len = bytes.len();
    let end = if bytes[pos] == b'\'' {
        scan_single_quote(bytes, pos)
    } else if bytes[pos] == b'"' {
        scan_double_quote(bytes, pos)
    } else if bytes[pos] == b'$' && pos + 1 < len && bytes[pos + 1] == b'\'' {
        scan_ansi_c_quote(bytes, pos)
    } else {
        return None;
    };

    // Only standalone if terminated by delimiter/EOF.
    if end == len || is_word_break(bytes[end]) {
        Some(end)
    } else {
        None
    }
}

fn scan_single_quote(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_ansi_c_quote(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 2;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_double_quote(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'"' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_word(bytes: &[u8], start: usize, brackets: &mut Vec<(usize, u8)>) -> usize {
    let len = bytes.len();
    let mut i = start;
    while i < len {
        let b = bytes[i];
        if is_word_break(b) {
            break;
        }
        if b == b'\\' {
            i = (i + 2).min(len);
            continue;
        }
        if b == b'\'' {
            i = scan_single_quote(bytes, i);
            continue;
        }
        if b == b'"' {
            i = scan_double_quote(bytes, i);
            continue;
        }
        if b == b'$' && i + 1 < len && bytes[i + 1] == b'\'' {
            i = scan_ansi_c_quote(bytes, i);
            continue;
        }
        if is_bracket_byte(b) {
            brackets.push((i, b));
        }
        i += 1;
    }
    i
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
        "sudo" | "command" | "builtin" | "exec" | "env" | "nohup" | "time"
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

fn find_matching_brackets(brackets: &[(usize, u8)], cursor: usize) -> Option<(usize, usize)> {
    let target_pos = if brackets.iter().any(|&(idx, _)| idx == cursor) {
        cursor
    } else if cursor > 0 && brackets.iter().any(|&(idx, _)| idx == cursor - 1) {
        cursor - 1
    } else {
        return None;
    };

    let mut stack: Vec<(usize, u8)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();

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
                }
            }
            _ => {}
        }
    }

    pairs
        .into_iter()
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
        assert_eq!(style_at(&spans, line, "sudo"), &Style::ValidCommand);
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
}
