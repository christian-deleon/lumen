//! Legacy `.bash_history` deduplication, deletion, and `HISTIGNORE` glob matching.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::fs_util::atomic_write_with_mode;

fn is_timestamp_line_bytes(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"#") else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 12 && rest.iter().all(u8::is_ascii_digit)
}

fn trim_trailing_ascii_ws_bytes(mut s: &[u8]) -> &[u8] {
    while let Some(&last) = s.last() {
        if last == b' ' || last == b'\t' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

/// Split raw `.bash_history` bytes into `(optional_timestamp_line, command_bytes)` entries.
/// When `#<epoch>` timestamp lines are present, all lines between consecutive timestamps are
/// kept together as a single multi-line entry.
fn split_history_entries_bytes(content: &[u8]) -> Vec<(Option<&[u8]>, &[u8])> {
    let mut line_spans: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start < content.len() {
        let nl = content[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(content.len(), |off| start + off);
        let end = if nl > start && content[nl - 1] == b'\r' {
            nl - 1
        } else {
            nl
        };
        line_spans.push((start, end));
        start = if nl < content.len() {
            nl + 1
        } else {
            content.len()
        };
    }

    let has_timestamps = line_spans
        .iter()
        .any(|&(s, e)| is_timestamp_line_bytes(&content[s..e]));
    if !has_timestamps {
        return line_spans
            .into_iter()
            .map(|(s, e)| (None, &content[s..e]))
            .collect();
    }

    let mut entries: Vec<(Option<&[u8]>, &[u8])> = Vec::new();
    let mut idx = 0usize;
    while idx < line_spans.len() {
        let (s, e) = line_spans[idx];
        if is_timestamp_line_bytes(&content[s..e]) {
            let ts = &content[s..e];
            idx += 1;
            let body_start_idx = idx;
            while idx < line_spans.len()
                && !is_timestamp_line_bytes(&content[line_spans[idx].0..line_spans[idx].1])
            {
                idx += 1;
            }
            if idx > body_start_idx {
                let cmd_start = line_spans[body_start_idx].0;
                let cmd_end = line_spans[idx - 1].1;
                entries.push((Some(ts), &content[cmd_start..cmd_end]));
            }
        } else {
            entries.push((None, &content[s..e]));
            idx += 1;
        }
    }
    entries
}

/// Deduplicate raw `.bash_history` bytes, preserving `#<epoch>` timestamps, multi-line
/// timestamped entries, and non-UTF-8 byte sequences intact.
pub fn dedup_history_bytes(content: &[u8], histignore: &str) -> Vec<u8> {
    let patterns = parse_histignore(histignore);
    let entries = split_history_entries_bytes(content);

    let mut seen: HashSet<&[u8]> = HashSet::with_capacity(entries.len());
    let mut kept: Vec<(Option<&[u8]>, &[u8])> = Vec::with_capacity(entries.len());

    for (ts, cmd) in entries.into_iter().rev() {
        let key = trim_trailing_ascii_ws_bytes(cmd);
        if key.is_empty() {
            continue;
        }
        if !patterns.is_empty() {
            let key_lossy = String::from_utf8_lossy(key);
            if patterns.iter().any(|pat| glob_matches(pat, &key_lossy)) {
                continue;
            }
        }
        if seen.insert(key) {
            kept.push((ts, cmd));
        }
    }

    kept.reverse();
    let mut out = Vec::with_capacity(content.len());
    for (ts, cmd) in kept {
        if let Some(t) = ts {
            out.extend_from_slice(t);
            out.push(b'\n');
        }
        out.extend_from_slice(cmd);
        out.push(b'\n');
    }
    out
}

/// Deduplicate raw `.bash_history` contents, preserving `#<epoch>` timestamps on the last
/// occurrence of each command (trailing spaces ignored for comparison) and dropping commands
/// matched by colon-separated `histignore` patterns.
pub fn dedup_history_text(content: &str, histignore: &str) -> String {
    let bytes = dedup_history_bytes(content.as_bytes(), histignore);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Deduplicate `path` in place if its mtime changed since `.mtime` stamp, preserving symlinks
/// and abandoning the write if a concurrent shell grew the file during the pass.
pub fn dedup_history_file(path: &Path, histignore: &str, force: bool) -> io::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let stamp = stamp_path(&target);

    let meta_before = fs::metadata(&target)?;
    if meta_before.len() == 0 {
        return Ok(false);
    }
    let stamp_before = format_mtime(&meta_before);

    if !force
        && let Ok(recorded) = fs::read_to_string(&stamp)
        && recorded.trim() == stamp_before
    {
        return Ok(false);
    }

    let bytes = fs::read(&target)?;
    let deduped = dedup_history_bytes(&bytes, histignore);

    let meta_after = fs::metadata(&target)?;
    if meta_after.len() != meta_before.len() {
        return Ok(false);
    }

    if deduped == bytes {
        let _ = atomic_write_with_mode(
            &stamp,
            format!("{stamp_before}\n").as_bytes(),
            0o600,
            "mtime",
        );
        return Ok(false);
    }

    atomic_rewrite_file(&target, &meta_before, &deduped, "lumos")?;

    if let Ok(new_meta) = fs::metadata(&target) {
        let _ = atomic_write_with_mode(
            &stamp,
            format!("{}\n", format_mtime(&new_meta)).as_bytes(),
            0o600,
            "mtime",
        );
    }
    Ok(true)
}

/// Remove every occurrence of `target` (ignoring trailing spaces/tabs) and its preceding
/// `#<epoch>` timestamp line from raw `.bash_history` bytes.
pub fn delete_history_entry_bytes(content: &[u8], target: &[u8]) -> Vec<u8> {
    let needle = trim_trailing_ascii_ws_bytes(target);
    if needle.is_empty() {
        return content.to_vec();
    }
    let entries = split_history_entries_bytes(content);

    let mut out = Vec::with_capacity(content.len());
    for (ts, cmd) in entries {
        if trim_trailing_ascii_ws_bytes(cmd) == needle {
            continue;
        }
        if let Some(t) = ts {
            out.extend_from_slice(t);
            out.push(b'\n');
        }
        out.extend_from_slice(cmd);
        out.push(b'\n');
    }
    out
}

/// Remove every occurrence of `target` (ignoring trailing spaces/tabs) and its preceding
/// `#<epoch>` timestamp line from raw `.bash_history` text.
pub fn delete_history_entry_text(content: &str, target: &str) -> String {
    let bytes = delete_history_entry_bytes(content.as_bytes(), target.as_bytes());
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Atomically remove all occurrences of `target_cmd` from `path` (preserving symlinks and
/// updating the `.mtime` stamp). Returns `Ok(true)` if the file was modified.
pub fn delete_history_entry_file(path: &Path, target_cmd: &str) -> io::Result<bool> {
    if !path.exists() || target_cmd.trim().is_empty() {
        return Ok(false);
    }
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::metadata(&target)?;
    let bytes = fs::read(&target)?;
    let updated = delete_history_entry_bytes(&bytes, target_cmd.as_bytes());
    if updated == bytes {
        return Ok(false);
    }

    atomic_rewrite_file(&target, &meta, &updated, "lumos.del")?;
    if let Ok(new_meta) = fs::metadata(&target) {
        let stamp = stamp_path(&target);
        let _ = atomic_write_with_mode(
            &stamp,
            format!("{}\n", format_mtime(&new_meta)).as_bytes(),
            0o600,
            "mtime",
        );
    }
    Ok(true)
}

fn atomic_rewrite_file(
    target: &Path,
    orig_meta: &fs::Metadata,
    contents: &[u8],
    tag: &str,
) -> io::Result<()> {
    #[cfg(unix)]
    let birth_mode = {
        use std::os::unix::fs::PermissionsExt;
        let clamped = (orig_meta.permissions().mode() & 0o777) & 0o600;
        if clamped == 0 { 0o600 } else { clamped }
    };
    #[cfg(not(unix))]
    let birth_mode = {
        let _ = orig_meta;
        0o600
    };
    atomic_write_with_mode(target, contents, birth_mode, tag)
}

fn stamp_path(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".mtime");
    PathBuf::from(os)
}

fn format_mtime(meta: &fs::Metadata) -> String {
    match meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
    {
        Some(d) => format!("{}.{:09}:{}", d.as_secs(), d.subsec_nanos(), meta.len()),
        None => format!("0:{}", meta.len()),
    }
}

pub(super) fn is_timestamp_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 12 && rest.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GlobToken {
    Literal(char),
    Star,
    Any,
}

pub(super) fn parse_histignore(histignore: &str) -> Vec<Vec<GlobToken>> {
    let mut out = Vec::new();
    for raw_pat in histignore.split(':') {
        if raw_pat.is_empty() || raw_pat == "&" {
            continue;
        }
        let mut tokens = Vec::new();
        let mut chars = raw_pat.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        tokens.push(GlobToken::Literal(escaped));
                    }
                }
                '*' => tokens.push(GlobToken::Star),
                '?' => tokens.push(GlobToken::Any),
                c => tokens.push(GlobToken::Literal(c)),
            }
        }
        if !tokens.is_empty() {
            out.push(tokens);
        }
    }
    out
}

pub(super) fn glob_matches(pat: &[GlobToken], text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let (mut pat_idx, mut txt_idx) = (0usize, 0usize);
    let (mut star_pat, mut star_txt) = (None::<usize>, 0usize);

    while txt_idx < chars.len() {
        match pat.get(pat_idx).copied() {
            Some(GlobToken::Literal(c)) if c == chars[txt_idx] => {
                pat_idx += 1;
                txt_idx += 1;
            }
            Some(GlobToken::Any) => {
                pat_idx += 1;
                txt_idx += 1;
            }
            Some(GlobToken::Star) => {
                star_pat = Some(pat_idx);
                star_txt = txt_idx;
                pat_idx += 1;
            }
            _ => {
                let Some(sp) = star_pat else {
                    return false;
                };
                pat_idx = sp + 1;
                star_txt += 1;
                txt_idx = star_txt;
            }
        }
    }

    while pat.get(pat_idx) == Some(&GlobToken::Star) {
        pat_idx += 1;
    }
    pat_idx == pat.len()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn dedup_keeps_last_occurrence_with_timestamp_and_applies_histignore() {
        let raw = "\
#1700000001
git status
#1700000002
cargo test --lib
#1700000003
ls
#1700000004
wtc feat/login
#1700000005
cargo test --lib   
#1700000006
git diff
";
        let ignore = "ls:gs:wtc:wtc *:clear:&";
        let got = dedup_history_text(raw, ignore);
        let want = "\
#1700000001
git status
#1700000005
cargo test --lib   
#1700000006
git diff
";
        assert_eq!(got, want);
    }

    #[test]
    fn dedup_handles_un_timestamped_entries_and_escaped_ampersands_in_histignore() {
        let raw = "echo one\necho two\necho one\ncd /tmp && ls\n";
        let ignore = r"cd * \&\& ls";
        let got = dedup_history_text(raw, ignore);
        assert_eq!(got, "echo two\necho one\n");
    }

    #[test]
    fn dedup_file_rewrites_once_and_skips_when_mtime_matches_stamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hist = dir.path().join(".bash_history");
        std::fs::write(&hist, "#100\necho a\n#200\nls\n#300\necho a\n").expect("write");

        let changed = dedup_history_file(&hist, "ls", false).expect("first dedup");
        assert!(changed);
        assert_eq!(
            std::fs::read_to_string(&hist).expect("read"),
            "#300\necho a\n"
        );

        let second = dedup_history_file(&hist, "ls", false).expect("cached dedup");
        assert!(!second);
    }

    #[test]
    fn delete_history_entry_removes_command_and_timestamp() {
        let raw = "#100\ngit status\n#200\nkubectl get podz\n#300\ncargo check\n";
        let got = delete_history_entry_text(raw, "kubectl get podz");
        assert_eq!(got, "#100\ngit status\n#300\ncargo check\n");
    }

    #[test]
    fn delete_history_entry_file_rewrites_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hist = dir.path().join(".bash_history");
        std::fs::write(&hist, "#100\necho keep\n#200\necho typo\n").expect("write");

        let changed = delete_history_entry_file(&hist, "echo typo").expect("delete");
        assert!(changed);
        assert_eq!(
            std::fs::read_to_string(&hist).expect("read"),
            "#100\necho keep\n"
        );
        assert!(!delete_history_entry_file(&hist, "echo typo").expect("second delete"));
    }

    #[test]
    fn dedup_and_delete_preserve_timestamped_multiline_entries_and_raw_bytes() {
        let raw = "\
#1700000001
for x in a b; do
echo \"$x\"
done
#1700000002
echo hi
#1700000003
for x in a b; do
echo \"$x\"
done
";
        let deduped = dedup_history_text(raw, "");
        let want = "\
#1700000002
echo hi
#1700000003
for x in a b; do
echo \"$x\"
done
";
        assert_eq!(deduped, want);

        let deleted = delete_history_entry_text(want, "for x in a b; do\necho \"$x\"\ndone");
        assert_eq!(deleted, "#1700000002\necho hi\n");

        let dir = tempfile::tempdir().expect("tempdir");
        let hist = dir.path().join(".bash_history");
        let raw_bytes = b"#100\necho \xff\xfe\n#200\necho ok\n#300\necho \xff\xfe\n";
        std::fs::write(&hist, raw_bytes).expect("write raw bytes");
        assert!(dedup_history_file(&hist, "", true).expect("dedup raw bytes"));
        assert_eq!(
            std::fs::read(&hist).expect("read raw bytes"),
            b"#200\necho ok\n#300\necho \xff\xfe\n"
        );
    }
}
