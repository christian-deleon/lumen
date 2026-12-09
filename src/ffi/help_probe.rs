//! Safe parallel `--help` subcommand tree probing and cache persistence for `Shift+Tab`.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use crate::picker::{ItemSource, PickerItem};
use crate::tree::{
    TreeEntry, TreeQuery, cache_file_path, deserialize_tree_cache,
    help_output_advertises_help_subcommand, merge_tree_entries, parse_help_subcommands,
    serialize_tree_cache, walk_command_tree_batched,
};

use super::symbols::shell_var;

static BACKGROUND_PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
static TREE_CACHE_DIRTY: AtomicBool = AtomicBool::new(false);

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

fn resolve_path_binary(cmd: &str) -> Option<(PathBuf, u64, u64)> {
    // Never auto-probe explicit/relative paths (e.g. `./deploy.sh`) that may execute side effects.
    if cmd.is_empty() || cmd.contains('/') {
        return None;
    }
    let path_var = shell_var(c"PATH")?;
    let candidate = std::env::split_paths(&path_var)
        .map(|dir| dir.join(cmd))
        .find(|p| p.is_file())?;
    let meta = fs::metadata(&candidate).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some((candidate, mtime, meta.len()))
}

pub(super) fn resolve_binary_meta(cmd: &str) -> Option<(u64, u64)> {
    let (_, mtime, size) = resolve_path_binary(cmd)?;
    Some((mtime, size))
}

/// Only background-probe compiled binaries (ELF/Mach-O) or executables in system-managed
/// directories so custom user scripts in `~/bin` or `~/.local/bin` are never auto-executed.
fn is_safe_background_probe_binary(path: &Path) -> bool {
    if let Some(parent) = path.parent().and_then(Path::to_str)
        && matches!(
            parent,
            "/usr/bin"
                | "/bin"
                | "/usr/sbin"
                | "/sbin"
                | "/usr/local/bin"
                | "/opt/homebrew/bin"
                | "/usr/share/omarchy/bin"
        )
    {
        return true;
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
pub(super) fn maybe_spawn_background_probe(cmd: &str, state_dir: &Path) {
    let Some((bin_path, mtime, size)) = resolve_path_binary(cmd) else {
        return;
    };
    if !is_safe_background_probe_binary(&bin_path) {
        return;
    }
    let cache_path = cache_file_path(state_dir, cmd, &[]);
    if let Ok(raw) = fs::read_to_string(&cache_path)
        && deserialize_tree_cache(&raw, mtime, size).is_some()
    {
        return;
    }
    if BACKGROUND_PROBE_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let cmd_owned = cmd.to_string();
    let _ = std::thread::Builder::new()
        .name("lumos-probe".to_string())
        .spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(1200);
            let discovered = walk_command_tree_batched(
                &[cmd_owned.as_str()],
                2,
                16,
                |batch| run_help_batch_parallel(batch, deadline),
                |_| true,
            );
            if let Some(parent) = cache_path.parent()
                && fs::create_dir_all(parent).is_ok()
            {
                let payload = serialize_tree_cache(mtime, size, &discovered);
                let tmp = cache_path.with_extension(format!("tsv.tmp.{}", std::process::id()));
                if fs::write(&tmp, payload).is_ok() && fs::rename(&tmp, &cache_path).is_ok() {
                    TREE_CACHE_DIRTY.store(true, Ordering::Release);
                }
            }
            BACKGROUND_PROBE_ACTIVE.store(false, Ordering::Release);
        });
}

pub(super) fn stream_and_cache_tree(
    query: &TreeQuery,
    bin_meta: Option<(u64, u64)>,
    cache_path: Option<&Path>,
    cwd: Option<&Path>,
    tx: &mpsc::Sender<PickerItem>,
) {
    let mut streamed_paths = HashSet::new();
    let mut disconnected = false;
    let mut next_rank = 0usize;

    let discovered = if bin_meta.is_some() {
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
            |batch| run_help_batch_parallel(batch, deadline),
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
        && let Some((mtime, size)) = bin_meta
        && let Some(path) = cache_path
        && let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_ok()
    {
        let payload = serialize_tree_cache(mtime, size, &discovered);
        let tmp = path.with_extension(format!("tsv.tmp.{}", std::process::id()));
        if fs::write(&tmp, payload).is_ok() && fs::rename(&tmp, path).is_ok() {
            TREE_CACHE_DIRTY.store(true, Ordering::Release);
        }
    }
}

fn run_help_batch_parallel(batch: &[Vec<String>], deadline: Instant) -> Vec<Option<String>> {
    const MAX_WORKERS: usize = 6;
    if batch.is_empty() || Instant::now() >= deadline {
        return vec![None; batch.len()];
    }
    if batch.len() == 1 {
        let refs: Vec<&str> = batch[0].iter().map(String::as_str).collect();
        return vec![run_help_probe(&refs, deadline)];
    }

    let mut results = Vec::with_capacity(batch.len());
    for chunk in batch.chunks(MAX_WORKERS) {
        if Instant::now() >= deadline {
            results.resize(batch.len(), None);
            break;
        }
        let chunk_out: Vec<Option<String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|args| {
                    scope.spawn(move || {
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        run_help_probe(&refs, deadline)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().ok().flatten())
                .collect()
        });
        results.extend(chunk_out);
    }
    results
}

fn run_help_probe(args: &[&str], overall_deadline: Instant) -> Option<String> {
    let first = run_help_once(args, "--help", overall_deadline);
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
        let fallback = run_help_once(args, "help", overall_deadline);
        if fallback
            .as_deref()
            .is_some_and(|t| !parse_help_subcommands(t).is_empty())
        {
            return fallback;
        }
    }
    first
}

fn run_help_once(args: &[&str], help_arg: &str, overall_deadline: Instant) -> Option<String> {
    let (cmd, rest) = args.split_first()?;
    let mut child = Command::new(cmd)
        .args(rest)
        .arg(help_arg)
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("PAGER", "cat")
        .env("AWS_PAGER", "")
        .env("MANPAGER", "cat")
        .env("GIT_PAGER", "cat")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let per_call_deadline = (Instant::now() + Duration::from_millis(800)).min(overall_deadline);
    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();

    std::thread::scope(|scope| {
        let out_handle = child.stdout.take().map(|mut s| {
            scope.spawn(move || {
                let mut buf = String::new();
                let _ = s.read_to_string(&mut buf);
                buf
            })
        });
        let err_handle = child.stderr.take().map(|mut s| {
            scope.spawn(move || {
                let mut buf = String::new();
                let _ = s.read_to_string(&mut buf);
                buf
            })
        });

        // Exited, reaped by Bash's SIGCHLD handler (ECHILD), or wait error all exit the loop.
        while let Ok(None) = child.try_wait() {
            if Instant::now() >= per_call_deadline {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        if let Some(h) = out_handle
            && let Ok(s) = h.join()
        {
            stdout_buf = s;
        }
        if let Some(h) = err_handle
            && let Ok(s) = h.join()
        {
            stderr_buf = s;
        }
    });

    if !stdout_buf.trim().is_empty() {
        Some(stdout_buf)
    } else if !stderr_buf.trim().is_empty() {
        Some(stderr_buf)
    } else {
        None
    }
}
