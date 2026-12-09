//! Safe parallel `--help` subcommand tree probing and cache persistence for `Shift+Tab`.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use crate::picker::{ItemSource, PickerItem};
use crate::tree::{
    TreeEntry, TreeQuery, merge_tree_entries, parse_help_subcommands, serialize_tree_cache,
    walk_command_tree_batched,
};

use super::symbols::shell_var;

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

pub(super) fn resolve_binary_meta(cmd: &str) -> Option<(u64, u64)> {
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
    Some((mtime, meta.len()))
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
        if fs::write(&tmp, payload).is_ok() {
            let _ = fs::rename(&tmp, path);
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

/// CLIs known to use a positional `help` subcommand instead of (or in addition to) `--help`.
fn allows_positional_help_fallback(cmd: &str) -> bool {
    matches!(
        cmd,
        "aws"
            | "az"
            | "brew"
            | "cargo"
            | "docker"
            | "flux"
            | "gcloud"
            | "gh"
            | "git"
            | "go"
            | "helm"
            | "jj"
            | "kubectl"
            | "nix"
            | "npm"
            | "omarchy"
            | "pnpm"
            | "rustup"
            | "systemctl"
            | "tailscale"
            | "terraform"
            | "tmux"
            | "tofu"
            | "uv"
            | "yarn"
    )
}

fn run_help_probe(args: &[&str], overall_deadline: Instant) -> Option<String> {
    let first = run_help_once(args, "--help", overall_deadline);
    if let Some(ref text) = first
        && !parse_help_subcommands(text).is_empty()
    {
        return first;
    }
    // Only fall back to `<cmd> [sub...] help` for CLIs known to treat `help` as a subcommand.
    if args
        .first()
        .is_some_and(|cmd| allows_positional_help_fallback(cmd))
        && first
            .as_deref()
            .is_none_or(|t| t.contains(" help") || args.len() == 1)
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
