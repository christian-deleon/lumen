//! Fast native Bash history deduplication with timestamp and `HISTIGNORE` support.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Deduplicate raw `.bash_history` contents, preserving `#<epoch>` timestamps on the last
/// occurrence of each command (trailing spaces ignored for comparison) and dropping commands
/// matched by colon-separated `histignore` patterns.
pub fn dedup_history_text(content: &str, histignore: &str) -> String {
    let patterns = parse_histignore(histignore);
    let mut entries: Vec<(Option<&str>, &str)> = Vec::new();
    let mut pending_ts: Option<&str> = None;

    for line in content.lines() {
        if is_timestamp_line(line) {
            pending_ts = Some(line);
        } else {
            entries.push((pending_ts.take(), line));
        }
    }

    let mut seen: HashSet<&str> = HashSet::with_capacity(entries.len());
    let mut kept: Vec<(Option<&str>, &str)> = Vec::with_capacity(entries.len());

    for (ts, cmd) in entries.into_iter().rev() {
        let key = cmd.trim_end_matches([' ', '\t']);
        if key.is_empty() {
            continue;
        }
        if patterns.iter().any(|pat| glob_matches(pat, key)) {
            continue;
        }
        if seen.insert(key) {
            kept.push((ts, cmd));
        }
    }

    kept.reverse();
    let mut out = String::with_capacity(content.len());
    for (ts, cmd) in kept {
        if let Some(t) = ts {
            out.push_str(t);
            out.push('\n');
        }
        out.push_str(cmd);
        out.push('\n');
    }
    out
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
    let raw = String::from_utf8_lossy(&bytes);
    let deduped = dedup_history_text(&raw, histignore);

    let meta_after = fs::metadata(&target)?;
    if meta_after.len() != meta_before.len() {
        return Ok(false);
    }

    if deduped == raw.as_ref() {
        let _ = fs::write(&stamp, format!("{stamp_before}\n"));
        return Ok(false);
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(".bash_history");
    let tmp = parent.join(format!(".{file_name}.lumen.{}", std::process::id()));
    fs::write(&tmp, deduped.as_bytes())?;
    let _ = fs::set_permissions(&tmp, meta_before.permissions());
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Ok(new_meta) = fs::metadata(&target) {
        let _ = fs::write(&stamp, format!("{}\n", format_mtime(&new_meta)));
    }
    Ok(true)
}

/// Remove every occurrence of `target` (ignoring trailing spaces/tabs) and its preceding
/// `#<epoch>` timestamp line from raw `.bash_history` text.
pub fn delete_history_entry_text(content: &str, target: &str) -> String {
    let needle = target.trim_end_matches([' ', '\t']);
    if needle.is_empty() {
        return content.to_string();
    }
    let mut entries: Vec<(Option<&str>, &str)> = Vec::new();
    let mut pending_ts: Option<&str> = None;

    for line in content.lines() {
        if is_timestamp_line(line) {
            pending_ts = Some(line);
        } else {
            entries.push((pending_ts.take(), line));
        }
    }

    let mut out = String::with_capacity(content.len());
    for (ts, cmd) in entries {
        if cmd.trim_end_matches([' ', '\t']) == needle {
            continue;
        }
        if let Some(t) = ts {
            out.push_str(t);
            out.push('\n');
        }
        out.push_str(cmd);
        out.push('\n');
    }
    out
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
    let raw = String::from_utf8_lossy(&bytes);
    let updated = delete_history_entry_text(&raw, target_cmd);
    if updated == raw.as_ref() {
        return Ok(false);
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(".bash_history");
    let tmp = parent.join(format!(".{file_name}.lumen.del.{}", std::process::id()));
    fs::write(&tmp, updated.as_bytes())?;
    let _ = fs::set_permissions(&tmp, meta.permissions());
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Ok(new_meta) = fs::metadata(&target) {
        let stamp = stamp_path(&target);
        let _ = fs::write(&stamp, format!("{}\n", format_mtime(&new_meta)));
    }
    Ok(true)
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

fn is_timestamp_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 12 && rest.bytes().all(|b| b.is_ascii_digit())
}

fn parse_histignore(histignore: &str) -> Vec<Vec<GlobToken>> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobToken {
    Literal(char),
    Star,
    Any,
}

fn glob_matches(pat: &[GlobToken], text: &str) -> bool {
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
}
