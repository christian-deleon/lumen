//! Safe parallel `--help` subcommand tree probing and cache persistence for `Shift+Tab`.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use crate::path_cache::is_slow_path_dir;
use crate::picker::{ItemSource, PickerItem};
use crate::tree::{
    TreeEntry, TreeQuery, cache_file_path, deserialize_tree_cache,
    help_output_advertises_help_subcommand, merge_tree_entries, parse_help_subcommands,
    serialize_tree_cache_with_cmd, walk_command_tree_batched,
};

use super::symbols::{
    configure_isolated_probe_command, effective_uid, kill_process_group, shell_var,
    spawn_masked_thread, with_blocked_async_signals,
};

const MAX_HELP_OUTPUT_BYTES: u64 = 256 * 1024;

static BACKGROUND_PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
static TREE_CACHE_DIRTY: AtomicBool = AtomicBool::new(false);
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_tmp_cache_path(cache_path: &Path) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    cache_path.with_extension(format!("tsv.tmp.{}.{seq}", std::process::id()))
}

/// Returns `true` for Windows interop executable/script extensions that must never be
/// auto-probed (e.g. GUI `.exe` binaries on WSL that ignore `--help` and spawn desktop windows).
pub(super) fn is_windows_interop_binary(cmd: &str) -> bool {
    let Some(ext) = Path::new(cmd).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe" | "msi" | "bat" | "cmd" | "com" | "scr" | "cpl" | "ps1"
    )
}

pub(super) fn take_tree_cache_dirty() -> bool {
    TREE_CACHE_DIRTY.swap(false, Ordering::AcqRel)
}

pub(super) fn tree_entry_to_picker_item(
    display_cmd: &str,
    entry: &TreeEntry,
    rank: usize,
) -> PickerItem {
    PickerItem {
        text: format!("{display_cmd} {}", entry.path),
        description: entry.description.clone(),
        recency_rank: rank,
        timestamp: None,
        frecency: 0.0,
        dir_frecency: 0.0,
        in_current_scope: false,
        source: ItemSource::SubcommandTree,
    }
}

fn resolve_path_binary_in(cmd: &str, path_var: &str) -> Option<(PathBuf, u64, u64)> {
    // Never auto-probe explicit/relative paths (e.g. `./deploy.sh`) that may execute side effects.
    if cmd.is_empty() || cmd.contains('/') || is_windows_interop_binary(cmd) {
        return None;
    }
    let (candidate, meta) = std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute() && !is_slow_path_dir(dir))
        .filter(|dir| {
            fs::metadata(dir).is_ok_and(|m| m.is_dir() && (m.permissions().mode() & 0o002) == 0)
        })
        .find_map(|dir| {
            let p = dir.join(cmd);
            let meta = fs::metadata(&p).ok()?;
            let mode = meta.permissions().mode();
            (meta.is_file() && (mode & 0o111) != 0 && (mode & 0o002) == 0).then_some((p, meta))
        })?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some((candidate, mtime, meta.len()))
}

pub(super) fn resolve_path_binary(cmd: &str) -> Option<(PathBuf, u64, u64)> {
    let path_var = shell_var(c"PATH")?;
    resolve_path_binary_in(cmd, &path_var)
}

/// Only background-probe compiled binaries (ELF/Mach-O) owned by root or the current user and
/// not world-writable, so custom shell scripts or untrusted files are never auto-executed.
fn is_safe_background_probe_binary(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let mode = meta.permissions().mode();
    let uid = meta.uid();
    let euid = effective_uid();
    if !meta.is_file() || (mode & 0o111) == 0 || (mode & 0o002) != 0 || (uid != 0 && uid != euid) {
        return false;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    // ELF or Mach-O (32/64/universal).
    magic == *b"\x7fELF"
        || matches!(
            magic,
            [0xfe, 0xed, 0xfa, 0xce | 0xcf]
                | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe]
        )
}

/// Spawn a single-flight, non-blocking background `--help` probe for `cmd` if its tree cache is
/// missing or stale, persisting `<state_dir>/trees/<cmd>.tsv` (even if empty so non-subcommand
/// utilities are only probed once per binary upgrade).
///
/// Returns `true` when the command is handled (spawned or permanently ineligible) and should be
/// recorded in `probed_commands`, or `false` if another probe is currently active and this command
/// should be retried later.
pub(super) fn maybe_spawn_background_probe(cmd: &str, path_raw: &str, state_dir: &Path) -> bool {
    if cmd.is_empty() || cmd.contains('/') || is_windows_interop_binary(cmd) {
        return true;
    }
    if BACKGROUND_PROBE_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }

    let cmd_owned = cmd.to_string();
    let path_owned = path_raw.to_string();
    let cache_path = cache_file_path(state_dir, cmd, &[]);
    let spawned = spawn_masked_thread("lumos-probe", move || {
        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                BACKGROUND_PROBE_ACTIVE.store(false, Ordering::Release);
            }
        }
        let _guard = ActiveGuard;

        let Some((bin_path, mtime, size)) = resolve_path_binary_in(&cmd_owned, &path_owned) else {
            return;
        };
        if !is_safe_background_probe_binary(&bin_path) {
            return;
        }
        if let Ok(raw) = fs::read_to_string(&cache_path)
            && deserialize_tree_cache(&raw, mtime, size).is_some()
        {
            return;
        }

        let deadline = Instant::now() + Duration::from_millis(1200);
        let discovered = walk_command_tree_batched(
            &[cmd_owned.as_str()],
            2,
            16,
            |batch| run_help_batch_parallel(&bin_path, batch, deadline),
            |_| true,
        );
        if let Some(parent) = cache_path.parent()
            && fs::create_dir_all(parent).is_ok()
        {
            let payload = serialize_tree_cache_with_cmd(&cmd_owned, mtime, size, &discovered);
            let tmp = unique_tmp_cache_path(&cache_path);
            if fs::write(&tmp, payload).is_ok() && fs::rename(&tmp, &cache_path).is_ok() {
                TREE_CACHE_DIRTY.store(true, Ordering::Release);
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    });
    if spawned.is_err() {
        BACKGROUND_PROBE_ACTIVE.store(false, Ordering::Release);
        return false;
    }
    true
}

pub(super) fn stream_and_cache_tree(
    query: &TreeQuery,
    resolved_bin: Option<&(PathBuf, u64, u64)>,
    cache_path: Option<&Path>,
    cwd: Option<&Path>,
    tx: &mpsc::Sender<PickerItem>,
) {
    let mut streamed_paths = HashSet::new();
    let mut disconnected = false;
    let mut next_rank = 0usize;

    let discovered = if let Some((bin_path, _, _)) = resolved_bin {
        let mut root_args: Vec<&str> = Vec::with_capacity(1 + query.alias_args.len());
        root_args.push(query.resolved_cmd.as_str());
        for arg in &query.alias_args {
            root_args.push(arg.as_str());
        }
        let deadline = Instant::now() + Duration::from_millis(2500);
        walk_command_tree_batched(
            &root_args,
            3,
            45,
            |batch| run_help_batch_parallel(bin_path, batch, deadline),
            |entry| {
                streamed_paths.insert(entry.path.clone());
                let item = tree_entry_to_picker_item(&query.display_cmd, entry, next_rank);
                next_rank += 1;
                if tx.send(item).is_err() {
                    disconnected = true;
                    return false;
                }
                true
            },
        )
    } else {
        Vec::new()
    };

    if !disconnected {
        let fallback = merge_tree_entries(Vec::new(), &query.resolved_cmd, &query.alias_args, cwd);
        for entry in fallback {
            if streamed_paths.insert(entry.path.clone()) {
                let item = tree_entry_to_picker_item(&query.display_cmd, &entry, next_rank);
                next_rank += 1;
                if tx.send(item).is_err() {
                    break;
                }
            }
        }
    }

    // Only persist the cache if the walk completed without early user interruption.
    if !disconnected
        && let Some((_, mtime, size)) = resolved_bin
        && let Some(path) = cache_path
        && let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_ok()
    {
        let mut root_cmd = query.resolved_cmd.clone();
        for arg in &query.alias_args {
            root_cmd.push(' ');
            root_cmd.push_str(arg);
        }
        let payload = serialize_tree_cache_with_cmd(&root_cmd, *mtime, *size, &discovered);
        let tmp = unique_tmp_cache_path(path);
        if fs::write(&tmp, payload).is_ok() && fs::rename(&tmp, path).is_ok() {
            TREE_CACHE_DIRTY.store(true, Ordering::Release);
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn run_help_batch_parallel(
    bin_path: &Path,
    batch: &[Vec<String>],
    deadline: Instant,
) -> Vec<Option<String>> {
    const MAX_WORKERS: usize = 6;
    if batch.is_empty() || Instant::now() >= deadline {
        return vec![None; batch.len()];
    }
    if batch.len() == 1 {
        let refs: Vec<&str> = batch[0].iter().map(String::as_str).collect();
        return vec![run_help_probe(bin_path, &refs, deadline)];
    }

    let mut results = Vec::with_capacity(batch.len());
    for chunk in batch.chunks(MAX_WORKERS) {
        if Instant::now() >= deadline {
            results.resize(batch.len(), None);
            break;
        }
        let chunk_out: Vec<Option<String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = with_blocked_async_signals(|| {
                chunk
                    .iter()
                    .map(|args| {
                        scope.spawn(move || {
                            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                            run_help_probe(bin_path, &refs, deadline)
                        })
                    })
                    .collect()
            });
            handles
                .into_iter()
                .map(|h| h.join().ok().flatten())
                .collect()
        });
        results.extend(chunk_out);
    }
    results
}

fn run_help_probe(bin_path: &Path, args: &[&str], overall_deadline: Instant) -> Option<String> {
    let first = run_help_once(bin_path, args, "--help", overall_deadline);
    if let Some(ref text) = first
        && !parse_help_subcommands(text).is_empty()
    {
        return first;
    }
    // Only fall back to `<cmd> [sub...] help` when the CLI's own `--help` output explicitly
    // advertises a `help` subcommand (e.g. `aws help`, `go help <command>`).
    if let Some(cmd) = args.first()
        && let Some(ref text) = first
        && help_output_advertises_help_subcommand(cmd, text)
    {
        let fallback = run_help_once(bin_path, args, "help", overall_deadline);
        if fallback
            .as_deref()
            .is_some_and(|t| !parse_help_subcommands(t).is_empty())
        {
            return fallback;
        }
    }
    first
}

fn spawn_bounded_pipe_reader<R: Read + Send + 'static>(pipe: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = spawn_masked_thread("lumos-probe-io", move || {
        let mut bytes = Vec::new();
        let _ = pipe.take(MAX_HELP_OUTPUT_BYTES).read_to_end(&mut bytes);
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    rx
}

fn run_help_once(
    bin_path: &Path,
    args: &[&str],
    help_arg: &str,
    overall_deadline: Instant,
) -> Option<String> {
    let (_, rest) = args.split_first()?;
    let mut cmd = Command::new(bin_path);
    cmd.args(rest)
        .arg(help_arg)
        .current_dir("/")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("PAGER", "cat")
        .env("AWS_PAGER", "")
        .env("MANPAGER", "cat")
        .env("GIT_PAGER", "cat")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_isolated_probe_command(&mut cmd);

    let mut child = cmd.spawn().ok()?;
    let pgid = child.id();
    let per_call_deadline = (Instant::now() + Duration::from_millis(800)).min(overall_deadline);

    let out_rx = child.stdout.take().map(spawn_bounded_pipe_reader);
    let err_rx = child.stderr.take().map(spawn_bounded_pipe_reader);

    // Exited, reaped by Bash's SIGCHLD handler (ECHILD), or wait error all exit the loop.
    while let Ok(None) = child.try_wait() {
        if Instant::now() >= per_call_deadline {
            kill_process_group(pgid);
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Always terminate any lingering grandchildren in the probe's detached session/process group.
    kill_process_group(pgid);

    let stdout_buf = out_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_millis(100)).ok())
        .unwrap_or_default();
    let stderr_buf = err_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_millis(100)).ok())
        .unwrap_or_default();

    if !stdout_buf.trim().is_empty() {
        Some(stdout_buf)
    } else if !stderr_buf.trim().is_empty() {
        Some(stderr_buf)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn resolve_path_binary_rejects_relative_world_writable_and_non_executable_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let safe_dir = dir.path().join("safe_bin");
        let ww_dir = dir.path().join("ww_bin");
        fs::create_dir_all(&safe_dir).expect("mkdir safe");
        fs::create_dir_all(&ww_dir).expect("mkdir ww");
        fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o755)).expect("chmod safe");
        fs::set_permissions(&ww_dir, fs::Permissions::from_mode(0o777)).expect("chmod ww");

        let non_exec = safe_dir.join("decoy_elf");
        fs::write(&non_exec, b"\x7fELF0000").expect("write non_exec");
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).expect("chmod 644");

        let ww_exec = ww_dir.join("ww_tool");
        fs::write(&ww_exec, b"\x7fELF0000").expect("write ww_exec");
        fs::set_permissions(&ww_exec, fs::Permissions::from_mode(0o755)).expect("chmod 755");

        let good_exec = safe_dir.join("good_tool");
        fs::write(&good_exec, b"\x7fELF0000").expect("write good_exec");
        fs::set_permissions(&good_exec, fs::Permissions::from_mode(0o755)).expect("chmod 755");

        let path_var = format!(".:{}:{}", ww_dir.display(), safe_dir.display());
        assert!(resolve_path_binary_in("decoy_elf", &path_var).is_none());
        assert!(resolve_path_binary_in("ww_tool", &path_var).is_none());
        assert_eq!(
            resolve_path_binary_in("good_tool", &path_var).map(|(p, _, _)| p),
            Some(good_exec)
        );
    }

    #[test]
    fn safe_background_probe_requires_owned_non_world_writable_compiled_binary() {
        let dir = tempfile::tempdir().expect("tempdir");

        let script = dir.path().join("script_tool");
        fs::write(&script, b"#!/bin/sh\necho hi\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod script");
        assert!(!is_safe_background_probe_binary(&script));

        let ww_elf = dir.path().join("ww_elf");
        fs::write(&ww_elf, b"\x7fELF0000").expect("write ww_elf");
        fs::set_permissions(&ww_elf, fs::Permissions::from_mode(0o777)).expect("chmod ww_elf");
        assert!(!is_safe_background_probe_binary(&ww_elf));

        let good_elf = dir.path().join("good_elf");
        fs::write(&good_elf, b"\x7fELF0000").expect("write good_elf");
        fs::set_permissions(&good_elf, fs::Permissions::from_mode(0o755)).expect("chmod good_elf");
        assert!(is_safe_background_probe_binary(&good_elf));
    }
}
