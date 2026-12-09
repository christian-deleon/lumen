//! Deduplicated, mtime-cached `$PATH` executable scanner with fast/slow directory partitioning.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

const SKIPPED_EXTENSIONS: &[&str] = &[
    "a", "ax", "bin", "bmp", "cab", "cat", "cer", "chm", "cpl", "crt", "dat", "dll", "drv",
    "dylib", "fon", "h", "hlp", "ico", "inf", "ini", "json", "la", "lib", "log", "md", "mfl",
    "mof", "msc", "msi", "msp", "mui", "nls", "o", "ocx", "otf", "p7b", "pdb", "pem", "png", "reg",
    "so", "sys", "tlb", "ttf", "txt", "wav", "winmd", "xml", "xsd", "xsl",
];

/// Partition `$PATH` into deduplicated `(fast_dirs, slow_dirs)` preserving first-seen order.
/// Slow directories (such as WSL `DrvFS` mounts under `/mnt/...`) are scanned in a second pass
/// so native Linux commands become available immediately.
pub fn split_unique_path_dirs(path_raw: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut fast = Vec::new();
    let mut slow = Vec::new();

    for dir in std::env::split_paths(path_raw) {
        if dir.as_os_str().is_empty() || !seen.insert(dir.clone()) {
            continue;
        }
        if is_slow_path_dir(&dir) {
            slow.push(dir);
        } else {
            fast.push(dir);
        }
    }
    (fast, slow)
}

/// Returns `true` for directories on typically slow cross-boundary mounts (e.g. WSL `/mnt/c/...`).
pub fn is_slow_path_dir(dir: &Path) -> bool {
    let mut comps = dir.components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::RootDir), Some(Component::Normal(s))) if s == "mnt"
    )
}

/// Returns `true` for filenames whose extension is known non-executable data/library clutter
/// (shared libraries, Windows DLLs/resources) so we avoid expensive `stat()` calls on them.
pub fn should_skip_filename(name: &str) -> bool {
    if name.contains(".so.") {
        return true;
    }
    let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SKIPPED_EXTENSIONS
        .iter()
        .any(|&skip| ext.eq_ignore_ascii_case(skip))
}

#[derive(Debug)]
struct CachedDir {
    mtime: Option<SystemTime>,
    bins: Vec<String>,
    #[cfg(test)]
    rescans: usize,
}

/// Per-directory `mtime`-keyed cache of executable names found under `$PATH`.
#[derive(Debug, Default)]
pub struct PathDirCache {
    dirs: HashMap<PathBuf, CachedDir>,
}

impl PathDirCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scan `dirs`, reusing cached entries whenever a directory's `mtime` is unchanged.
    /// Returns the union of executable filenames found across `dirs`.
    pub fn scan_dirs(&mut self, dirs: &[PathBuf]) -> HashSet<String> {
        let mut out = HashSet::with_capacity(2048);
        for dir in dirs {
            let cur_mtime = fs::metadata(dir).ok().and_then(|m| m.modified().ok());
            let Some(mtime) = cur_mtime else {
                self.dirs.remove(dir);
                continue;
            };
            if let Some(cached) = self.dirs.get(dir)
                && cached.mtime == Some(mtime)
            {
                out.extend(cached.bins.iter().cloned());
                continue;
            }

            let bins = scan_single_dir(dir);
            out.extend(bins.iter().cloned());

            #[cfg(test)]
            let rescans = self.dirs.get(dir).map_or(0, |c| c.rescans) + 1;
            self.dirs.insert(
                dir.clone(),
                CachedDir {
                    mtime: Some(mtime),
                    bins,
                    #[cfg(test)]
                    rescans,
                },
            );
        }
        out
    }

    /// Drop cached directories that are no longer present in `active_dirs`.
    pub fn retain_dirs(&mut self, active_dirs: &[PathBuf]) {
        let keep: HashSet<&Path> = active_dirs.iter().map(PathBuf::as_path).collect();
        self.dirs.retain(|k, _| keep.contains(k.as_path()));
    }

    #[cfg(test)]
    fn dir_rescan_count(&self, dir: &Path) -> usize {
        self.dirs.get(dir).map_or(0, |c| c.rescans)
    }
}

fn scan_single_dir(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut bins = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if should_skip_filename(name) {
            continue;
        }
        if is_executable_file(&entry.path()) {
            bins.push(name.to_string());
        }
    }
    bins
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    use super::*;

    fn write_file(dir: &Path, name: &str, executable: bool) {
        let path = dir.join(name);
        fs::write(&path, b"#!/bin/sh\n").expect("write test file");
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod test file");
    }

    #[test]
    fn splits_deduplicates_and_partitions_wsl_mnt_dirs() {
        let raw = "/usr/bin:/mnt/c/WINDOWS/system32:/usr/bin::/home/u/.local/bin:/mnt/c/WINDOWS/system32:/mnt/d/tools";
        let (fast, slow) = split_unique_path_dirs(raw);
        assert_eq!(
            fast,
            vec![
                PathBuf::from("/usr/bin"),
                PathBuf::from("/home/u/.local/bin"),
            ]
        );
        assert_eq!(
            slow,
            vec![
                PathBuf::from("/mnt/c/WINDOWS/system32"),
                PathBuf::from("/mnt/d/tools"),
            ]
        );
    }

    #[test]
    fn skips_shared_libs_and_windows_non_executable_clutter() {
        assert!(should_skip_filename("libfoo.so"));
        assert!(should_skip_filename("libfoo.so.1.2"));
        assert!(should_skip_filename("libbar.dylib"));
        assert!(should_skip_filename("kernel32.dll"));
        assert!(should_skip_filename("KERNEL32.DLL"));
        assert!(should_skip_filename("en-US.mui"));
        assert!(should_skip_filename("ntoskrnl.sys"));
        assert!(should_skip_filename("schema.xml"));
        assert!(should_skip_filename("cimwin32.mof"));

        assert!(!should_skip_filename("git"));
        assert!(!should_skip_filename("code.exe"));
        assert!(!should_skip_filename("cmd.EXE"));
        assert!(!should_skip_filename("deploy.sh"));
        assert!(!should_skip_filename("tool.py"));
        assert!(!should_skip_filename("run.bat"));
        assert!(!should_skip_filename("build.cmd"));
        assert!(!should_skip_filename("script.ps1"));
    }

    #[test]
    fn scans_executables_and_reuses_cache_when_mtime_unchanged() {
        let dir = tempdir().expect("tempdir");
        write_file(dir.path(), "mytool", true);
        write_file(dir.path(), "readme.txt", true);
        write_file(dir.path(), "helper.dll", true);
        write_file(dir.path(), "notes", false);

        let dirs = vec![dir.path().to_path_buf()];
        let mut cache = PathDirCache::new();

        let first = cache.scan_dirs(&dirs);
        assert!(first.contains("mytool"));
        assert!(!first.contains("readme.txt"));
        assert!(!first.contains("helper.dll"));
        assert!(!first.contains("notes"));
        assert_eq!(cache.dir_rescan_count(dir.path()), 1);

        // Second scan with unchanged directory mtime must hit the cache without re-walking.
        let second = cache.scan_dirs(&dirs);
        assert_eq!(first, second);
        assert_eq!(cache.dir_rescan_count(dir.path()), 1);
    }

    #[test]
    fn retain_dirs_evicts_removed_directories() {
        let dir_a = tempdir().expect("tempdir a");
        let dir_b = tempdir().expect("tempdir b");
        write_file(dir_a.path(), "alpha", true);
        write_file(dir_b.path(), "beta", true);

        let mut cache = PathDirCache::new();
        let _ = cache.scan_dirs(&[dir_a.path().to_path_buf(), dir_b.path().to_path_buf()]);
        assert_eq!(cache.dir_rescan_count(dir_a.path()), 1);
        assert_eq!(cache.dir_rescan_count(dir_b.path()), 1);

        cache.retain_dirs(&[dir_a.path().to_path_buf()]);
        assert_eq!(cache.dir_rescan_count(dir_a.path()), 1);
        assert_eq!(cache.dir_rescan_count(dir_b.path()), 0);
    }
}
