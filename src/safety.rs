//! Destructive command classification and prefix-confidence gating built on `src/shell/`.

use std::collections::HashMap;
use std::hash::BuildHasher;

use crate::config::SuggestConfig;
use crate::shell::{
    ArgKind, CommandSegment, ResolvedCommand, parse as parse_shell, resolve_command,
};

const MAX_SUBSTITUTION_DEPTH: usize = 3;

/// Severity tier for destructive shell operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DestructiveLevel {
    /// Relocating or overwriting operations (`mv`, `cp`).
    Mutate,
    /// Irreversible delete, wipe, force-reset, or resource-destruction operations.
    Destroy,
}

/// A single destructive trigger located within a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestructiveMatch {
    pub level: DestructiveLevel,
    /// Byte offset where the destructive trigger token ends in the analyzed command line.
    pub trigger_end: usize,
    /// Byte offset where the containing segment ends.
    pub segment_end: usize,
    /// Whether non-flag positional operands follow the trigger in this segment.
    pub has_positional_after_trigger: bool,
}

/// Result of analyzing a command line for destructive operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafetyAnalysis {
    pub level: Option<DestructiveLevel>,
    pub matches: Vec<DestructiveMatch>,
}

impl SafetyAnalysis {
    fn push(&mut self, m: DestructiveMatch) {
        self.level = Some(match self.level {
            Some(prev) => prev.max(m.level),
            None => m.level,
        });
        self.matches.push(m);
    }
}

fn cmd_basename(raw: &str) -> &str {
    raw.rsplit('/').next().unwrap_or(raw)
}

fn matches_rule(rule: &str, cmd_base: &str, sub: Option<&str>) -> bool {
    let mut parts = rule.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if first != cmd_base {
        return false;
    }
    match parts.next() {
        None => true,
        Some(second) => sub == Some(second),
    }
}

fn is_ignored(cmd_base: &str, sub: Option<&str>, cfg: &SuggestConfig) -> bool {
    cfg.destructive_ignore
        .iter()
        .any(|rule| matches_rule(rule, cmd_base, sub))
}

fn is_extra(cmd_base: &str, sub: Option<&str>, cfg: &SuggestConfig) -> bool {
    cfg.destructive_extra
        .iter()
        .any(|rule| matches_rule(rule, cmd_base, sub))
}

fn is_non_subcommand_tool(cmd_base: &str) -> bool {
    matches!(
        cmd_base,
        "echo"
            | "printf"
            | "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "ag"
            | "ack"
            | "sed"
            | "awk"
            | "cat"
            | "less"
            | "more"
            | "head"
            | "tail"
            | "man"
            | "info"
            | "tldr"
            | "which"
            | "whereis"
            | "type"
            | "whatis"
            | "apropos"
            | "wc"
            | "sort"
            | "uniq"
            | "diff"
    )
}

fn is_read_cutoff_verb(word: &str) -> bool {
    matches!(
        word,
        "get"
            | "describe"
            | "list"
            | "ls"
            | "show"
            | "view"
            | "status"
            | "log"
            | "logs"
            | "diff"
            | "search"
            | "find"
            | "check"
            | "test"
            | "bench"
            | "help"
            | "explain"
            | "inspect"
            | "cat"
            | "print"
            | "version"
    )
}

fn is_destructive_subcommand_verb(word: &str) -> bool {
    matches!(
        word,
        "delete"
            | "destroy"
            | "uninstall"
            | "purge"
            | "prune"
            | "drop"
            | "rm"
            | "rmi"
            | "rb"
            | "remove"
            | "nuke"
            | "wipe"
            | "terminate"
    ) || word.starts_with("delete-")
        || word.starts_with("destroy-")
        || word.starts_with("terminate-")
        || word.starts_with("purge-")
}

fn short_flag_contains(flag: &str, ch: u8) -> bool {
    flag.starts_with('-')
        && !flag.starts_with("--")
        && flag.len() > 1
        && flag.as_bytes()[1..].contains(&ch)
}

fn flag_triggers_verb(verb: &str, flag: &str) -> bool {
    match verb {
        "reset" => flag == "--hard",
        "clean" => flag == "--force" || short_flag_contains(flag, b'f'),
        "push" => {
            matches!(
                flag,
                "--force" | "--force-with-lease" | "--force-if-includes"
            ) || short_flag_contains(flag, b'f')
        }
        "branch" => short_flag_contains(flag, b'D'),
        _ => false,
    }
}

/// Classify a bare command word (for Tier 2 command completion and fuzzy catalog gating).
#[must_use]
pub fn is_destructive_command_word(cmd: &str, cfg: &SuggestConfig) -> Option<DestructiveLevel> {
    let base = cmd_basename(cmd);
    if is_ignored(base, None, cfg) {
        return None;
    }
    if is_extra(base, None, cfg) {
        return Some(DestructiveLevel::Destroy);
    }
    if matches!(
        base,
        "rm" | "rmdir"
            | "unlink"
            | "shred"
            | "srm"
            | "wipe"
            | "dd"
            | "truncate"
            | "mkfs"
            | "mkswap"
            | "wipefs"
            | "blkdiscard"
            | "fdisk"
            | "sfdisk"
            | "parted"
            | "gdisk"
            | "sgdisk"
    ) || base.starts_with("mkfs.")
    {
        return Some(DestructiveLevel::Destroy);
    }
    if matches!(base, "mv" | "cp") {
        return Some(DestructiveLevel::Mutate);
    }
    None
}

/// Classify a `(root_cmd, subcommand)` pair (for Tier 3 subcommand completion and fuzzy catalog).
#[must_use]
pub fn is_destructive_subcommand_word(
    root_cmd: &str,
    sub: &str,
    cfg: &SuggestConfig,
) -> Option<DestructiveLevel> {
    let base = cmd_basename(root_cmd);
    if is_ignored(base, Some(sub), cfg) {
        return None;
    }
    if is_extra(base, Some(sub), cfg) {
        return Some(DestructiveLevel::Destroy);
    }
    if is_non_subcommand_tool(base) {
        return None;
    }
    if is_destructive_subcommand_verb(sub) {
        return Some(DestructiveLevel::Destroy);
    }
    None
}

fn has_positional_after(line: &str, seg: &CommandSegment, trigger_end: usize) -> bool {
    let mut after_double_dash = false;
    for arg in &seg.args {
        if arg.range.start < trigger_end {
            if &line[arg.range.clone()] == "--" {
                after_double_dash = true;
            }
            continue;
        }
        let text = &line[arg.range.clone()];
        if text == "--" {
            after_double_dash = true;
            continue;
        }
        match arg.kind {
            ArgKind::Redirect | ArgKind::RedirectTarget => {}
            ArgKind::Flag | ArgKind::FlagWithValue => {
                if after_double_dash {
                    return true;
                }
            }
            ArgKind::Plain | ArgKind::Quoted => return true,
        }
    }
    false
}

fn xargs_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "-n" | "-L"
            | "-I"
            | "-P"
            | "-d"
            | "-E"
            | "-s"
            | "-a"
            | "-J"
            | "-S"
            | "--max-args"
            | "--max-lines"
            | "--replace"
            | "--max-procs"
            | "--delimiter"
            | "--eof"
            | "--max-chars"
            | "--arg-file"
    )
}

fn analyze_inner<S: BuildHasher>(
    line: &str,
    base_offset: usize,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
    depth: usize,
    out: &mut SafetyAnalysis,
) {
    let parsed = parse_shell(line);
    for seg in &parsed.segments {
        analyze_segment(line, seg, base_offset, aliases, cfg, depth, out);
        if depth < MAX_SUBSTITUTION_DEPTH {
            for sub_range in &seg.substitutions {
                let raw_sub = &line[sub_range.clone()];
                let prefix_len = if raw_sub.starts_with("$(")
                    || raw_sub.starts_with("<(")
                    || raw_sub.starts_with(">(")
                {
                    2
                } else {
                    continue;
                };
                let inner_end = if raw_sub.ends_with(')') && raw_sub.len() > prefix_len {
                    raw_sub.len() - 1
                } else {
                    raw_sub.len()
                };
                let inner = &raw_sub[prefix_len..inner_end];
                analyze_inner(
                    inner,
                    base_offset + sub_range.start + prefix_len,
                    aliases,
                    cfg,
                    depth + 1,
                    out,
                );
            }
        }
    }
}

fn analyze_find_segment<S: BuildHasher>(
    line: &str,
    seg: &CommandSegment,
    base_offset: usize,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
    depth: usize,
    out: &mut SafetyAnalysis,
) {
    let seg_end = base_offset + seg.range.end;
    let mut idx = 0;
    while idx < seg.args.len() {
        let arg = &seg.args[idx];
        let text = &line[arg.range.clone()];
        if text == "-delete" {
            let trigger_end = arg.range.end;
            out.push(DestructiveMatch {
                level: DestructiveLevel::Destroy,
                trigger_end: base_offset + trigger_end,
                segment_end: seg_end,
                has_positional_after_trigger: has_positional_after(line, seg, trigger_end),
            });
        } else if matches!(text, "-exec" | "-execdir" | "-ok" | "-okdir")
            && depth < MAX_SUBSTITUTION_DEPTH
        {
            let start_idx = idx + 1;
            let mut end_idx = start_idx;
            while end_idx < seg.args.len() {
                let t = &line[seg.args[end_idx].range.clone()];
                if matches!(t, ";" | "\\;" | "+") {
                    break;
                }
                end_idx += 1;
            }
            if start_idx < end_idx {
                let sub_start = seg.args[start_idx].range.start;
                let sub_end = seg.args[end_idx - 1].range.end;
                analyze_inner(
                    &line[sub_start..sub_end],
                    base_offset + sub_start,
                    aliases,
                    cfg,
                    depth + 1,
                    out,
                );
            }
            idx = end_idx;
        }
        idx += 1;
    }
}

fn analyze_xargs_segment<S: BuildHasher>(
    line: &str,
    seg: &CommandSegment,
    base_offset: usize,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
    depth: usize,
    out: &mut SafetyAnalysis,
) {
    let mut skip_next = false;
    for arg in &seg.args {
        if skip_next {
            skip_next = false;
            continue;
        }
        let text = &line[arg.range.clone()];
        match arg.kind {
            ArgKind::Redirect | ArgKind::RedirectTarget | ArgKind::FlagWithValue => {}
            ArgKind::Flag => {
                if text != "--" && xargs_flag_takes_value(text) {
                    skip_next = true;
                }
            }
            ArgKind::Plain | ArgKind::Quoted => {
                let sub_start = arg.range.start;
                let sub_end = seg.range.end;
                analyze_inner(
                    &line[sub_start..sub_end],
                    base_offset + sub_start,
                    aliases,
                    cfg,
                    depth + 1,
                    out,
                );
                break;
            }
        }
    }
}

fn analyze_subcommands_in_segment(
    line: &str,
    seg: &CommandSegment,
    base_offset: usize,
    resolved: &ResolvedCommand,
    cmd_end: usize,
    cfg: &SuggestConfig,
    out: &mut SafetyAnalysis,
) {
    let root_base = cmd_basename(&resolved.resolved);
    let baked_subcommands = &resolved.baked_subcommands;
    let seg_end = base_offset + seg.range.end;
    let mut active_force_verb: Option<(&str, usize)> = None;
    for baked in baked_subcommands {
        if let Some(level) = is_destructive_subcommand_word(root_base, baked, cfg) {
            out.push(DestructiveMatch {
                level,
                trigger_end: base_offset + cmd_end,
                segment_end: seg_end,
                has_positional_after_trigger: has_positional_after(line, seg, cmd_end),
            });
            return;
        }
        if is_read_cutoff_verb(baked) {
            return;
        }
        if matches!(baked.as_str(), "reset" | "clean" | "push" | "branch")
            && active_force_verb.is_none()
        {
            active_force_verb = Some((baked.as_str(), cmd_end));
        }
    }

    let mut plain_seen = baked_subcommands.len();
    for arg in &seg.args {
        let text = &line[arg.range.clone()];
        match arg.kind {
            ArgKind::Redirect | ArgKind::RedirectTarget | ArgKind::Quoted => {}
            ArgKind::Flag | ArgKind::FlagWithValue => {
                if let Some((verb, verb_end)) = active_force_verb
                    && !is_ignored(root_base, Some(verb), cfg)
                    && flag_triggers_verb(verb, text)
                {
                    let trigger_end = verb_end.max(arg.range.end);
                    out.push(DestructiveMatch {
                        level: DestructiveLevel::Destroy,
                        trigger_end: base_offset + trigger_end,
                        segment_end: seg_end,
                        has_positional_after_trigger: has_positional_after(line, seg, trigger_end),
                    });
                    return;
                }
            }
            ArgKind::Plain => {
                if plain_seen < 3 {
                    if let Some(level) = is_destructive_subcommand_word(root_base, text, cfg) {
                        let trigger_end = arg.range.end;
                        out.push(DestructiveMatch {
                            level,
                            trigger_end: base_offset + trigger_end,
                            segment_end: seg_end,
                            has_positional_after_trigger: has_positional_after(
                                line,
                                seg,
                                trigger_end,
                            ),
                        });
                        return;
                    }
                    if is_read_cutoff_verb(text) {
                        return;
                    }
                    if matches!(text, "reset" | "clean" | "push" | "branch")
                        && active_force_verb.is_none()
                    {
                        active_force_verb = Some((text, arg.range.end));
                    }
                    plain_seen += 1;
                }
            }
        }
    }
}

fn analyze_segment<S: BuildHasher>(
    line: &str,
    seg: &CommandSegment,
    base_offset: usize,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
    depth: usize,
    out: &mut SafetyAnalysis,
) {
    let Some(cmd_tok) = &seg.command else {
        return;
    };
    let Some(resolved) = resolve_command(seg, aliases) else {
        return;
    };
    let root_base = cmd_basename(&resolved.resolved);
    let seg_end = base_offset + seg.range.end;

    if let Some(level) = is_destructive_command_word(root_base, cfg) {
        let trigger_end = cmd_tok.range.end;
        out.push(DestructiveMatch {
            level,
            trigger_end: base_offset + trigger_end,
            segment_end: seg_end,
            has_positional_after_trigger: has_positional_after(line, seg, trigger_end),
        });
        return;
    }

    if resolved.via_alias
        && let Some(alias_val) = aliases.get(&cmd_tok.text)
        && depth < MAX_SUBSTITUTION_DEPTH
    {
        let mut alias_analysis = SafetyAnalysis::default();
        let empty: HashMap<String, String> = HashMap::new();
        analyze_inner(alias_val, 0, &empty, cfg, depth + 1, &mut alias_analysis);
        if let Some(level) = alias_analysis.level {
            let trigger_end = cmd_tok.range.end;
            out.push(DestructiveMatch {
                level,
                trigger_end: base_offset + trigger_end,
                segment_end: seg_end,
                has_positional_after_trigger: has_positional_after(line, seg, trigger_end),
            });
            return;
        }
    }

    if root_base == "find" {
        analyze_find_segment(line, seg, base_offset, aliases, cfg, depth, out);
        return;
    }

    if matches!(root_base, "xargs" | "parallel") && depth < MAX_SUBSTITUTION_DEPTH {
        analyze_xargs_segment(line, seg, base_offset, aliases, cfg, depth, out);
        return;
    }

    if is_non_subcommand_tool(root_base) {
        return;
    }

    analyze_subcommands_in_segment(
        line,
        seg,
        base_offset,
        &resolved,
        cmd_tok.range.end,
        cfg,
        out,
    );
}

/// Analyze a command line for destructive operations across wrappers, aliases, chains,
/// `find`, `xargs`/`parallel`, and nested command substitutions.
#[must_use]
pub fn analyze_command<S: BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
) -> SafetyAnalysis {
    let mut out = SafetyAnalysis::default();
    analyze_inner(line, 0, aliases, cfg, 0, &mut out);
    out
}

/// Classify the highest destructive severity of a command line, if any.
#[must_use]
pub fn classify_command<S: BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
) -> Option<DestructiveLevel> {
    analyze_command(line, aliases, cfg).level
}

/// Count typed characters after a destructive trigger.
///
/// When `positional_only` is true, flags (like `-rf`, `--force`) and redirections do not
/// count toward the target prefix until `--` is passed.
fn count_typed_after_trigger(slice: &str, positional_only: bool) -> usize {
    if !positional_only {
        return slice.chars().filter(|c| !c.is_whitespace()).count();
    }
    // Prefix with a dummy command word so `parse_shell` classifies all tokens in `slice` as args.
    let synthetic = format!("_ {slice}");
    let parsed = parse_shell(&synthetic);
    let Some(seg) = parsed.segments.first() else {
        return 0;
    };
    let mut after_double_dash = false;
    let mut count = 0usize;
    for arg in &seg.args {
        let text = &synthetic[arg.range.clone()];
        if text == "--" {
            after_double_dash = true;
            continue;
        }
        match arg.kind {
            ArgKind::Redirect | ArgKind::RedirectTarget => {}
            ArgKind::Flag | ArgKind::FlagWithValue => {
                if after_double_dash {
                    count += text.chars().count();
                }
            }
            ArgKind::Plain | ArgKind::Quoted => {
                count += text.chars().count();
            }
        }
    }
    count
}

fn check_matches_against_prefix(
    typed_in_candidate_coords: &str,
    user_typed_floor: usize,
    matches: &[DestructiveMatch],
    min_chars: usize,
) -> bool {
    for m in matches {
        if typed_in_candidate_coords.len() < m.trigger_end {
            return false;
        }
        let start = m.trigger_end.max(user_typed_floor);
        let end = typed_in_candidate_coords.len().min(m.segment_end);
        let after = if start <= end {
            &typed_in_candidate_coords[start..end]
        } else {
            ""
        };
        let counted = count_typed_after_trigger(after, m.has_positional_after_trigger);
        if counted < min_chars {
            return false;
        }
    }
    true
}

/// Return `true` if `typed` has cleared every destructive trigger and target-prefix
/// requirement for `candidate` under `cfg`.
#[must_use]
pub fn allows_destructive_prefix<S: BuildHasher>(
    typed: &str,
    candidate: &str,
    aliases: &HashMap<String, String, S>,
    cfg: &SuggestConfig,
) -> bool {
    if !cfg.gate_destructive {
        return true;
    }
    let analysis = analyze_command(candidate, aliases, cfg);
    if analysis.matches.is_empty() {
        return true;
    }

    if candidate.starts_with(typed) {
        return check_matches_against_prefix(
            typed,
            0,
            &analysis.matches,
            cfg.destructive_min_chars,
        );
    }

    // Handle alias-prefixed typing against an expanded history candidate
    // (e.g. `typed = "rmf ta"`, `alias rmf='rm -rf'`, `candidate = "rm -rf target/debug"`).
    let parsed_typed = parse_shell(typed);
    if let Some(seg) = parsed_typed.segments.first()
        && !seg.bypasses_aliases()
        && let Some(cmd) = &seg.command
        && let Some(alias_val) = aliases.get(&cmd.text)
    {
        let alias_trimmed = alias_val.trim_end();
        let expanded = format!(
            "{}{}{}",
            &typed[..cmd.range.start],
            alias_trimmed,
            &typed[cmd.range.end..]
        );
        if candidate.starts_with(&expanded) {
            let user_typed_floor = cmd.range.start + alias_trimmed.len();
            return check_matches_against_prefix(
                &expanded,
                user_typed_floor,
                &analysis.matches,
                cfg.destructive_min_chars,
            );
        }
    }

    // Non-prefix match (for example inline fuzzy suggestion): require the user's own typed
    // buffer to contain a destructive trigger and enough target chars.
    let typed_analysis = analyze_command(typed, aliases, cfg);
    let Some(typed_level) = typed_analysis.level else {
        return false;
    };
    let Some(cand_level) = analysis.level else {
        return true;
    };
    if typed_level < cand_level {
        return false;
    }
    check_matches_against_prefix(typed, 0, &typed_analysis.matches, cfg.destructive_min_chars)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;

    fn empty_aliases() -> HashMap<String, String> {
        HashMap::new()
    }

    #[test]
    fn classifies_file_disk_and_relocate_commands_across_wrappers_and_aliases() {
        let cfg = SuggestConfig::default();
        let aliases = HashMap::from([("rmf".to_string(), "rm -rf".to_string())]);

        for cmd in [
            "rm -rf build",
            "/bin/rm foo",
            "\\rm foo",
            "FOO=1 sudo -u root dd of=/dev/sdb",
            "shred secret",
            "truncate -s 0 a",
            "mkfs.ext4 /dev/sdb1",
            "rmf target/debug",
        ] {
            assert_eq!(
                classify_command(cmd, &aliases, &cfg),
                Some(DestructiveLevel::Destroy),
                "expected Destroy for `{cmd}`"
            );
        }

        for cmd in ["mv a b", "sudo cp -a src dst"] {
            assert_eq!(
                classify_command(cmd, &aliases, &cfg),
                Some(DestructiveLevel::Mutate),
                "expected Mutate for `{cmd}`"
            );
        }

        for cmd in ["ls -la", "cat README.md"] {
            assert_eq!(
                classify_command(cmd, &aliases, &cfg),
                None,
                "expected non-destructive for `{cmd}`"
            );
        }
    }

    #[test]
    fn classifies_vcs_cloud_and_indirect_destructive_operations_without_false_positives() {
        let cfg = SuggestConfig::default();
        let aliases = empty_aliases();

        for cmd in [
            "kubectl delete pod api",
            "terraform destroy",
            "tofu destroy",
            "helm uninstall app",
            "docker system prune -af",
            "docker rm web",
            "aws s3 rb s3://b",
            "git reset --hard HEAD~1",
            "git clean -fd",
            "git push --force origin main",
            "git push -f",
            "git branch -D feat",
            "find . -name '*.tmp' -delete",
            "find . -exec rm {} +",
            "ls | xargs -0 -r rm -f",
            "echo $(rm foo)",
        ] {
            assert_eq!(
                classify_command(cmd, &aliases, &cfg),
                Some(DestructiveLevel::Destroy),
                "expected Destroy for `{cmd}`"
            );
        }

        for cmd in [
            "git push origin main",
            "git push -u origin feat",
            "git reset HEAD~1",
            "git clean -n",
            "cargo clean",
            "rg delete src/",
            "grep destroy app.log",
            "man rm",
            "kubectl get pod delete-worker",
            "cargo test delete_command",
            "git commit -m \"delete old helper\"",
        ] {
            assert_eq!(
                classify_command(cmd, &aliases, &cfg),
                None,
                "expected non-destructive for `{cmd}`"
            );
        }
    }

    #[test]
    fn prefix_gate_requires_typed_trigger_and_non_flag_target_chars() {
        let cfg = SuggestConfig::default();
        let aliases = HashMap::from([("rmf".to_string(), "rm -rf".to_string())]);

        let rm_cand = "rm -rf target/debug";
        for blocked in ["", "r", "rm", "rm ", "rm -r", "rm -rf ", "rm -rf t"] {
            assert!(
                !allows_destructive_prefix(blocked, rm_cand, &aliases, &cfg),
                "expected `{blocked}` to be blocked for `{rm_cand}`"
            );
        }
        assert!(allows_destructive_prefix(
            "rm -rf ta",
            rm_cand,
            &aliases,
            &cfg
        ));

        // Alias with baked flags: `-rf` inside `rmf` must not count as typed target chars.
        assert!(!allows_destructive_prefix("rmf ", rm_cand, &aliases, &cfg));
        assert!(!allows_destructive_prefix("rmf t", rm_cand, &aliases, &cfg));
        assert!(allows_destructive_prefix("rmf ta", rm_cand, &aliases, &cfg));

        // Chained destructive segment must not ghost before the destructive trigger + target.
        let chain_cand = "make build && rm -rf dist";
        assert!(!allows_destructive_prefix(
            "make build",
            chain_cand,
            &aliases,
            &cfg
        ));
        assert!(!allows_destructive_prefix(
            "make build && rm ",
            chain_cand,
            &aliases,
            &cfg
        ));
        assert!(allows_destructive_prefix(
            "make build && rm -rf di",
            chain_cand,
            &aliases,
            &cfg
        ));

        // Flag-triggered destructive command (`git push --force`) requires typing the force flag + target.
        let push_cand = "git push --force origin main";
        assert!(!allows_destructive_prefix(
            "git push ",
            push_cand,
            &aliases,
            &cfg
        ));
        assert!(!allows_destructive_prefix(
            "git push -",
            push_cand,
            &aliases,
            &cfg
        ));
        assert!(allows_destructive_prefix(
            "git push --force or",
            push_cand,
            &aliases,
            &cfg
        ));

        // Flag-only post-trigger command (`docker system prune -af`) requires min_chars after trigger.
        let prune_cand = "docker system prune -af";
        assert!(!allows_destructive_prefix(
            "docker system ",
            prune_cand,
            &aliases,
            &cfg
        ));
        assert!(!allows_destructive_prefix(
            "docker system prune ",
            prune_cand,
            &aliases,
            &cfg
        ));
        assert!(allows_destructive_prefix(
            "docker system prune -a",
            prune_cand,
            &aliases,
            &cfg
        ));
    }

    #[test]
    fn honors_destructive_extra_and_destructive_ignore_overrides() {
        let aliases = empty_aliases();
        let cfg = SuggestConfig {
            destructive_extra: vec!["just nuke".to_string()],
            destructive_ignore: vec!["cp".to_string()],
            ..SuggestConfig::default()
        };

        assert_eq!(
            classify_command("just nuke prod", &aliases, &cfg),
            Some(DestructiveLevel::Destroy)
        );
        assert_eq!(classify_command("cp a b", &aliases, &cfg), None);
    }
}
