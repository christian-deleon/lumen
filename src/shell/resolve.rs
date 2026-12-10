//! Canonical alias resolution, subcommand-slot extraction, and span-preserving line patching.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::ops::Range;

use super::parse::{ArgKind, CommandSegment, parse};
use super::scan::is_plain_subcommand_token;

/// Resolved command identity for a [`CommandSegment`] after optional one-hop alias expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand {
    /// Command word as typed by the user (unescaped, e.g. `"k"` or `"git"`).
    pub typed: String,
    /// Underlying executable/command after resolving one-hop alias and its wrappers (e.g. `"kubectl"`).
    pub resolved: String,
    /// Plain non-flag subcommand words already baked into the alias (e.g. `["get"]` for `alias kg='kubectl get'`).
    pub baked_subcommands: Vec<String>,
    /// True if `typed` was resolved through `aliases`.
    pub via_alias: bool,
}

/// Resolve a typed command word and optional raw alias definition into its underlying root command
/// and baked-in subcommands (skipping any env assignments, wrappers, and wrapper/command flags).
#[must_use]
pub fn resolve_alias_target(typed: &str, alias_value: Option<&str>) -> ResolvedCommand {
    let Some(raw_alias) = alias_value else {
        return ResolvedCommand {
            typed: typed.to_string(),
            resolved: typed.to_string(),
            baked_subcommands: Vec::new(),
            via_alias: false,
        };
    };

    let parsed = parse(raw_alias);
    let Some(seg) = parsed.segments.first() else {
        return ResolvedCommand {
            typed: typed.to_string(),
            resolved: typed.to_string(),
            baked_subcommands: Vec::new(),
            via_alias: false,
        };
    };
    let Some(cmd) = &seg.command else {
        return ResolvedCommand {
            typed: typed.to_string(),
            resolved: typed.to_string(),
            baked_subcommands: Vec::new(),
            via_alias: false,
        };
    };

    let baked_subcommands = seg
        .args
        .iter()
        .filter(|a| a.kind == ArgKind::Plain)
        .map(|a| &raw_alias[a.range.clone()])
        .filter(|w| is_plain_subcommand_token(w))
        .map(ToString::to_string)
        .collect();

    ResolvedCommand {
        typed: typed.to_string(),
        resolved: cmd.text.clone(),
        baked_subcommands,
        via_alias: true,
    }
}

/// Resolve a segment's command against `aliases`, respecting alias-bypass rules (`\cmd`, `'cmd'`,
/// `command cmd`, `builtin cmd`).
#[must_use]
pub fn resolve_command<S: BuildHasher>(
    seg: &CommandSegment,
    aliases: &HashMap<String, String, S>,
) -> Option<ResolvedCommand> {
    let cmd = seg.command.as_ref()?;
    if cmd.text.is_empty() {
        return None;
    }
    let alias_val = if seg.bypasses_aliases() {
        None
    } else {
        aliases.get(&cmd.text).map(String::as_str)
    };
    Some(resolve_alias_target(&cmd.text, alias_val))
}

/// Candidate subcommand slots found in a [`CommandSegment`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubcommandSlots {
    /// Primary subcommand token span (None if already baked into the alias or not yet typed).
    pub primary: Option<Range<usize>>,
    /// Nested subcommand token span (e.g. `kustomization` in `flux reconcile kustomization`).
    pub nested: Option<Range<usize>>,
}

/// Locate the primary and nested subcommand token spans in `seg`, skipping flags and
/// redirects, and taking into account any subcommands already baked into an alias.
///
/// `is_sub(word)` and `is_nested(sub, word)` let callers disambiguate when a bare flag like
/// `-n prod` precedes the real subcommand (`kubectl -n prod get pods`). If a plain word follows
/// a bare flag, it is treated as a subcommand candidate only if it is recognized by `is_sub` /
/// `is_nested` OR no later plain word is recognized (and it isn't ambiguous when `strict_after_flag`
/// is true).
#[must_use]
pub fn find_subcommand_slots<F1, F2>(
    line: &str,
    seg: &CommandSegment,
    baked_subcommands: &[String],
    mut is_sub: F1,
    mut is_nested: F2,
) -> SubcommandSlots
where
    F1: FnMut(&str) -> bool,
    F2: FnMut(&str, &str) -> bool,
{
    let mut slots = SubcommandSlots::default();
    if baked_subcommands.len() >= 2 {
        return slots;
    }

    let mut active_sub: Option<String> = baked_subcommands.first().cloned();
    let mut prev_was_bare_flag = false;

    for (idx, arg) in seg.args.iter().enumerate() {
        match arg.kind {
            ArgKind::Flag => {
                prev_was_bare_flag = true;
            }
            ArgKind::FlagWithValue | ArgKind::Redirect | ArgKind::RedirectTarget => {
                prev_was_bare_flag = false;
            }
            ArgKind::Quoted => {
                prev_was_bare_flag = false;
                // A quoted positional word ends subcommand hunting once we're past bare flags.
            }
            ArgKind::Plain => {
                let word = &line[arg.range.clone()];
                if !is_plain_subcommand_token(word) {
                    prev_was_bare_flag = false;
                    continue;
                }

                if active_sub.is_none() {
                    if is_sub(word) {
                        slots.primary = Some(arg.range.clone());
                        active_sub = Some(word.to_string());
                        prev_was_bare_flag = false;
                        continue;
                    }
                    if prev_was_bare_flag {
                        // Could be a flag value like `kubectl -n prod get`: skip it so `get`
                        // can still be matched as the primary subcommand.
                        prev_was_bare_flag = false;
                        continue;
                    }
                    // Unambiguous first plain positional word: candidate primary subcommand slot.
                    slots.primary = Some(arg.range.clone());
                    active_sub = Some(word.to_string());
                    prev_was_bare_flag = false;
                } else if slots.nested.is_none() {
                    let sub_name = active_sub.as_deref().unwrap_or("");
                    if is_nested(sub_name, word) {
                        slots.nested = Some(arg.range.clone());
                        break;
                    }
                    if prev_was_bare_flag {
                        prev_was_bare_flag = false;
                        continue;
                    }
                    // Only record a non-matching nested candidate if no later plain token matches.
                    let later_matches = seg.args[idx + 1..]
                        .iter()
                        .filter(|a| a.kind == ArgKind::Plain)
                        .any(|a| {
                            let w = &line[a.range.clone()];
                            is_plain_subcommand_token(w) && is_nested(sub_name, w)
                        });
                    if !later_matches {
                        slots.nested = Some(arg.range.clone());
                        break;
                    }
                    prev_was_bare_flag = false;
                }
            }
        }
    }

    slots
}

/// Apply one or more non-overlapping `(Range<usize>, replacement)` edits to `line` in a single pass,
/// preserving all surrounding whitespace, quotes, flags, redirects, and pipeline stages.
#[must_use]
pub fn replace_spans(line: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    if edits.is_empty() {
        return line.to_string();
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(line.len() + 16);
    let mut cursor = 0usize;
    for (range, replacement) in edits {
        if range.start < cursor || range.end > line.len() {
            continue;
        }
        out.push_str(&line[cursor..range.start]);
        out.push_str(&replacement);
        cursor = range.end;
    }
    out.push_str(&line[cursor..]);
    out
}
