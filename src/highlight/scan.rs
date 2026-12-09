//! Low-level byte scanners and lexical token predicates for Bash syntax highlighting.

use super::Style;

pub(super) fn find_matching_paren(bytes: &[u8], open_paren: usize, end: usize) -> Option<usize> {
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

pub(super) fn is_escaped_at(bytes: &[u8], body_start: usize, idx: usize) -> bool {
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
pub(super) fn scan_variable_ref(bytes: &[u8], pos: usize, end: usize) -> Option<(usize, bool)> {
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

pub(super) fn scan_operator_or_redirect(
    bytes: &[u8],
    pos: usize,
    end: usize,
) -> Option<(usize, Style, bool)> {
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

pub(super) fn scan_standalone_quoted(bytes: &[u8], pos: usize, limit: usize) -> Option<usize> {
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

pub(super) fn scan_single_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

pub(super) fn scan_ansi_c_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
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

pub(super) fn scan_double_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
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

pub(super) fn scan_word(
    bytes: &[u8],
    start: usize,
    limit: usize,
    brackets: &mut Vec<(usize, u8)>,
) -> usize {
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

pub(super) fn unescape_backslashes(word: &str) -> String {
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

pub(super) fn is_plain_subcommand_token(word: &str) -> bool {
    !word.is_empty() && !word.contains(['/', '=', '$', '\'', '"', '\\', '*', '?', '(', ')'])
}

pub(super) fn is_url(word: &str) -> bool {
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

pub(super) fn is_glob(word: &str) -> bool {
    word.contains('*') || word.contains('?')
}

pub(super) fn is_number(word: &str) -> bool {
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

pub(super) fn is_word_break(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'|' | b'&' | b';' | b'(' | b')' | b'<' | b'>'
    )
}

pub(super) fn is_bracket_byte(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}')
}

pub(super) fn is_env_assignment(word: &str) -> bool {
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

pub(super) fn is_wrapper_command(word: &str) -> bool {
    matches!(
        word,
        "sudo" | "command" | "builtin" | "exec" | "env" | "nohup" | "time" | "nice"
    )
}

pub(super) fn is_chain_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "elif" | "else" | "then" | "while" | "until" | "do" | "!"
    )
}

pub(super) fn is_shell_keyword(word: &str) -> bool {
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
