//! `LS_COLORS` parser and filesystem path highlighter.

use std::fs;
use std::path::{Path, PathBuf};

use crate::path_cache::is_slow_path_dir;

/// Returns `true` when `token` resolves to a slow cross-boundary mount (such as `/mnt/...`),
/// either directly or relative to `cwd`, so keystroke highlighting can skip blocking `lstat()`.
pub fn is_slow_fs_path(token: &str, cwd: Option<&Path>, home: Option<&str>) -> bool {
    if token.is_empty() || token == "-" {
        return false;
    }
    let expanded = expand_tilde(token, home);
    if expanded.is_absolute() {
        return is_slow_path_dir(&expanded);
    }
    cwd.is_some_and(is_slow_path_dir)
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
    if !sgr.bytes().all(|b| b.is_ascii_digit() || b == b';') {
        return String::new();
    }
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

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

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

    #[test]
    fn detects_slow_cross_boundary_paths_both_absolute_and_relative() {
        assert!(is_slow_fs_path("/mnt/c/Users/alice/file.txt", None, None));
        assert!(is_slow_fs_path(
            "file.txt",
            Some(Path::new("/mnt/c/Users/alice")),
            None
        ));
        assert!(!is_slow_fs_path(
            "file.txt",
            Some(Path::new("/home/alice")),
            Some("/home/alice")
        ));
        assert!(!is_slow_fs_path(
            "/tmp/local.txt",
            Some(Path::new("/mnt/c/Users/alice")),
            None
        ));
    }

    #[test]
    fn ls_colors_rejects_escape_injected_sgr_values() {
        let ls = LsColors::from_env_str("di=01;34m\x1b]52;c;evil\x07:*.rs=31;bad:ex=01;32");
        assert_eq!(ls.dir, "01;34");
        assert_eq!(ls.extensions.len(), 0);
        assert_eq!(ls.exec, "01;32");
    }
}
