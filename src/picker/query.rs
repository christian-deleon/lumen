//! Query parser and structured execution filter evaluator for the `Ctrl+R` history picker.
//!
//! Splits the query bar using `src/shell/scan` quoting/escaping primitives into structured
//! execution filters (`cwd:`, `exit:`, `after:`, `before:`, `duration:`) and extended text terms
//! handled by [`crate::fuzzy::PreparedQuery`].

use std::collections::HashMap;

use crate::fuzzy::PreparedQuery;
use crate::shell::scan::{
    scan_double_quote, scan_single_quote, unescape_backslashes, unquote_word,
};

use super::{PickerExecution, ScopeMode};

/// Shell environment and clock context used to resolve relative `cwd:` and `after:`/`before:` filters.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct QueryContext<'a> {
    pub(super) now: u64,
    pub(super) tz_offset_secs: i64,
    pub(super) current_cwd: Option<&'a str>,
    pub(super) home: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CwdFilter {
    Subtree(String),
    Substring(String),
}

impl CwdFilter {
    fn matches(&self, event_cwd: &str) -> bool {
        match self {
            Self::Subtree(target) => {
                if target == "/" {
                    event_cwd.starts_with('/')
                } else {
                    event_cwd == target
                        || (event_cwd.starts_with(target.as_str())
                            && event_cwd.as_bytes().get(target.len()) == Some(&b'/'))
                }
            }
            Self::Substring(needle_lower) => event_cwd
                .to_ascii_lowercase()
                .contains(needle_lower.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExitFilter {
    Eq(i32),
    Ne(i32),
    Gt(i32),
    Ge(i32),
    Lt(i32),
    Le(i32),
}

impl ExitFilter {
    const fn matches(self, code: i32) -> bool {
        match self {
            Self::Eq(v) => code == v,
            Self::Ne(v) => code != v,
            Self::Gt(v) => code > v,
            Self::Ge(v) => code >= v,
            Self::Lt(v) => code < v,
            Self::Le(v) => code <= v,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DurationFilter {
    Gt(u64),
    Ge(u64),
    Lt(u64),
    Le(u64),
}

impl DurationFilter {
    const fn matches(self, ms: u64) -> bool {
        match self {
            Self::Gt(v) => ms > v,
            Self::Ge(v) => ms >= v,
            Self::Lt(v) => ms < v,
            Self::Le(v) => ms <= v,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HistoryFilter {
    Cwd(CwdFilter),
    Exit(ExitFilter),
    After(u64),
    Before(u64),
    Duration(DurationFilter),
    Invalid,
}

#[derive(Debug, Clone)]
pub(super) struct ParsedPickerQuery {
    pub(super) filters: Vec<HistoryFilter>,
    pub(super) text_terms: Vec<String>,
    pub(super) text_query: PreparedQuery,
}

pub(super) fn parse_picker_query(
    query: &str,
    ctx: QueryContext<'_>,
    enable_history_filters: bool,
) -> ParsedPickerQuery {
    let mut filters = Vec::new();
    let mut text_terms = Vec::new();

    for raw_tok in scan_picker_tokens(query) {
        if let Some((key, raw_val)) = split_filter_token(raw_tok) {
            if enable_history_filters && let Some(filter) = parse_history_filter(key, raw_val, ctx)
            {
                filters.push(filter);
            }
            continue;
        }
        let unescaped = if raw_tok.contains('\\') {
            unescape_backslashes(raw_tok)
        } else {
            raw_tok.to_string()
        };
        if !unescaped.is_empty() {
            text_terms.push(unescaped);
        }
    }

    let text_query = PreparedQuery::from_extended_terms(&text_terms);
    ParsedPickerQuery {
        filters,
        text_terms,
        text_query,
    }
}

impl ParsedPickerQuery {
    #[must_use]
    pub(super) fn has_filters(&self) -> bool {
        !self.filters.is_empty()
    }

    #[must_use]
    pub(super) fn has_exit_filter(&self) -> bool {
        self.filters
            .iter()
            .any(|f| matches!(f, HistoryFilter::Exit(_)))
    }

    #[must_use]
    pub(super) fn has_positive_text(&self) -> bool {
        self.text_query.has_positive_terms()
    }

    #[must_use]
    pub(super) fn expand_alias_query(
        &self,
        aliases: &HashMap<String, String>,
    ) -> Option<PreparedQuery> {
        if aliases.is_empty() || self.text_terms.is_empty() {
            return None;
        }
        let first = &self.text_terms[0];
        let (prefix_anchor, lookup) = match first.strip_prefix('^') {
            Some(rest) if !rest.is_empty() && !rest.ends_with('$') => (true, rest),
            _ if !first.starts_with(['!', '\'']) && !first.ends_with('$') => {
                (false, first.as_str())
            }
            _ => return None,
        };
        let expansion = aliases.get(lookup)?.trim();
        if expansion.is_empty() || expansion == lookup {
            return None;
        }

        let mut expanded_terms: Vec<String> = Vec::with_capacity(self.text_terms.len() + 2);
        let mut exp_words = expansion.split_whitespace();
        let first_word = exp_words.next()?;
        if prefix_anchor {
            expanded_terms.push(format!("^{first_word}"));
        } else {
            expanded_terms.push(first_word.to_string());
        }
        for w in exp_words {
            expanded_terms.push(w.to_string());
        }
        for rest in &self.text_terms[1..] {
            expanded_terms.push(rest.clone());
        }
        Some(PreparedQuery::from_extended_terms(&expanded_terms))
    }

    #[must_use]
    pub(super) fn precompute_cwd_matches(&self, cwd_pool: &[String]) -> Option<Vec<bool>> {
        let cwd_filters: Vec<&CwdFilter> = self
            .filters
            .iter()
            .filter_map(|f| match f {
                HistoryFilter::Cwd(c) => Some(c),
                _ => None,
            })
            .collect();
        if cwd_filters.is_empty() {
            return None;
        }
        Some(
            cwd_pool
                .iter()
                .map(|dir| cwd_filters.iter().all(|f| f.matches(dir)))
                .collect(),
        )
    }

    #[must_use]
    pub(super) fn matches_execution(
        &self,
        exec: PickerExecution,
        scope_mode: ScopeMode,
        cwd_matches: Option<&[bool]>,
    ) -> bool {
        if !exec.in_scope(scope_mode) {
            return false;
        }
        for filter in &self.filters {
            let ok = match filter {
                HistoryFilter::Invalid => false,
                HistoryFilter::Cwd(_) => exec
                    .cwd_id
                    .and_then(|id| cwd_matches?.get(id as usize).copied())
                    .unwrap_or(false),
                HistoryFilter::Exit(f) => exec.exit_code.is_some_and(|c| f.matches(c)),
                HistoryFilter::After(ts) => exec.timestamp > 0 && exec.timestamp >= *ts,
                HistoryFilter::Before(ts) => exec.timestamp > 0 && exec.timestamp < *ts,
                HistoryFilter::Duration(f) => exec.duration_ms.is_some_and(|ms| f.matches(ms)),
            };
            if !ok {
                return false;
            }
        }
        true
    }

    #[must_use]
    pub(super) fn matches_fallback_timestamp(&self, timestamp: Option<u64>) -> bool {
        for filter in &self.filters {
            let ok = match filter {
                HistoryFilter::After(ts) => timestamp.is_some_and(|t| t > 0 && t >= *ts),
                HistoryFilter::Before(ts) => timestamp.is_some_and(|t| t > 0 && t < *ts),
                HistoryFilter::Cwd(_)
                | HistoryFilter::Exit(_)
                | HistoryFilter::Duration(_)
                | HistoryFilter::Invalid => false,
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

fn scan_picker_tokens(query: &str) -> Vec<&str> {
    let bytes = query.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let start = i;
        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() {
                break;
            }
            if b == b'\\' {
                i = (i + 2).min(len);
                continue;
            }
            if b == b'"' {
                i = scan_double_quote(bytes, i, len);
                continue;
            }
            // Only treat `'` as a shell quote when it immediately follows a filter colon
            // (e.g. `cwd:'~/My Projects'`), never when it starts an fzf `'exact` text term.
            if b == b'\'' && i > start && bytes[i - 1] == b':' {
                i = scan_single_quote(bytes, i, len);
                continue;
            }
            i += 1;
        }
        out.push(&query[start..i]);
    }
    out
}

fn split_filter_token(tok: &str) -> Option<(&str, &str)> {
    let (key, val) = tok.split_once(':')?;
    match key {
        "cwd" | "exit" | "after" | "before" | "duration" => Some((key, val)),
        _ => None,
    }
}

fn unquote_filter_value(raw: &str) -> String {
    if raw.starts_with('"') && (raw.len() == 1 || !raw.ends_with('"')) {
        return unescape_backslashes(&raw[1..]);
    }
    if raw.starts_with('\'') && (raw.len() == 1 || !raw.ends_with('\'')) {
        return raw[1..].to_string();
    }
    unquote_word(raw)
}

fn parse_history_filter(key: &str, raw_val: &str, ctx: QueryContext<'_>) -> Option<HistoryFilter> {
    match key {
        "cwd" => parse_cwd_filter(raw_val, ctx),
        "exit" => parse_exit_filter(raw_val),
        "after" => parse_time_filter(raw_val, ctx, true),
        "before" => parse_time_filter(raw_val, ctx, false),
        "duration" => parse_duration_filter(raw_val),
        _ => None,
    }
}

fn parse_cwd_filter(raw: &str, ctx: QueryContext<'_>) -> Option<HistoryFilter> {
    let val = unquote_filter_value(raw);
    if val.is_empty() {
        return None;
    }
    if val.starts_with('/') || val.starts_with('~') || val.starts_with('.') {
        let expanded = expand_cwd_target(&val, ctx.current_cwd, ctx.home);
        let normalized = normalize_lexical_path(&expanded);
        Some(HistoryFilter::Cwd(CwdFilter::Subtree(normalized)))
    } else {
        Some(HistoryFilter::Cwd(CwdFilter::Substring(
            val.to_ascii_lowercase(),
        )))
    }
}

fn expand_cwd_target(val: &str, current_cwd: Option<&str>, home: Option<&str>) -> String {
    if val == "~" {
        return home.unwrap_or("~").to_string();
    }
    if let Some(rest) = val.strip_prefix("~/")
        && let Some(h) = home
    {
        return format!("{h}/{rest}");
    }
    if (val == "." || val == ".." || val.starts_with("./") || val.starts_with("../"))
        && let Some(cwd) = current_cwd
    {
        return format!("{cwd}/{val}");
    }
    val.to_string()
}

fn normalize_lexical_path(path: &str) -> String {
    let is_abs = path.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !stack.is_empty() && stack.last() != Some(&"..") {
                    stack.pop();
                } else if !is_abs {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    if is_abs {
        if stack.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", stack.join("/"))
        }
    } else if stack.is_empty() {
        ".".to_string()
    } else {
        stack.join("/")
    }
}

fn parse_exit_filter(raw: &str) -> Option<HistoryFilter> {
    let val = unquote_filter_value(raw);
    if val.is_empty() {
        return None;
    }
    let (ctor, num_str): (fn(i32) -> ExitFilter, &str) = if let Some(r) = val.strip_prefix("!=") {
        (ExitFilter::Ne, r)
    } else if let Some(r) = val.strip_prefix('!') {
        (ExitFilter::Ne, r)
    } else if let Some(r) = val.strip_prefix(">=") {
        (ExitFilter::Ge, r)
    } else if let Some(r) = val.strip_prefix("<=") {
        (ExitFilter::Le, r)
    } else if let Some(r) = val.strip_prefix('>') {
        (ExitFilter::Gt, r)
    } else if let Some(r) = val.strip_prefix('<') {
        (ExitFilter::Lt, r)
    } else {
        (ExitFilter::Eq, val.as_str())
    };
    if num_str.is_empty() || num_str == "-" {
        return None;
    }
    match num_str.parse::<i32>() {
        Ok(code) => Some(HistoryFilter::Exit(ctor(code))),
        Err(_) => Some(HistoryFilter::Invalid),
    }
}

fn parse_time_filter(raw: &str, ctx: QueryContext<'_>, is_after: bool) -> Option<HistoryFilter> {
    let val = unquote_filter_value(raw);
    if val.is_empty() {
        return None;
    }
    let ts =
        parse_relative_age(&val, ctx.now).or_else(|| parse_iso_datetime(&val, ctx.tz_offset_secs));
    match ts {
        Some(epoch) => Some(if is_after {
            HistoryFilter::After(epoch)
        } else {
            HistoryFilter::Before(epoch)
        }),
        None => Some(HistoryFilter::Invalid),
    }
}

fn parse_relative_age(s: &str, now: u64) -> Option<u64> {
    let unit_start = s.bytes().position(|b| !b.is_ascii_digit())?;
    if unit_start == 0 {
        return None;
    }
    let amount: u64 = s[..unit_start].parse().ok()?;
    let mult = match s[unit_start..].to_ascii_lowercase().as_str() {
        "s" => 1u64,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    Some(now.saturating_sub(amount.saturating_mul(mult)))
}

fn parse_iso_datetime(s: &str, tz_offset_secs: i64) -> Option<u64> {
    let (date_part, time_part, is_utc) = match s.find(['T', 't']) {
        Some(idx) => {
            let time_raw = &s[idx + 1..];
            let (t, utc) = match time_raw.strip_suffix(['Z', 'z']) {
                Some(stripped) => (stripped, true),
                None => (time_raw, false),
            };
            (&s[..idx], Some(t), utc)
        }
        None => (s, None, false),
    };

    let (year, month, day) = parse_iso_date(date_part)?;
    let (hour, min, sec) = match time_part {
        Some(t) => parse_iso_time(t)?,
        None => (0, 0, 0),
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec);
    let epoch = if is_utc { secs } else { secs - tz_offset_secs };
    u64::try_from(epoch).ok()
}

fn parse_iso_date(s: &str) -> Option<(i32, u32, u32)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year: i32 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return None;
    }
    Some((year, month, day))
}

fn parse_iso_time(s: &str) -> Option<(u32, u32, u32)> {
    let b = s.as_bytes();
    let (hour, min, sec) = match b.len() {
        5 if b[2] == b':' => (s[0..2].parse().ok()?, s[3..5].parse().ok()?, 0u32),
        8 if b[2] == b':' && b[5] == b':' => (
            s[0..2].parse().ok()?,
            s[3..5].parse().ok()?,
            s[6..8].parse().ok()?,
        ),
        _ => return None,
    };
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    Some((hour, min, sec))
}

const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

const fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's Gregorian civil-date to Unix days algorithm.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_duration_filter(raw: &str) -> Option<HistoryFilter> {
    let val = unquote_filter_value(raw);
    if val.is_empty() {
        return None;
    }
    let (ctor, rest): (fn(u64) -> DurationFilter, &str) = if let Some(r) = val.strip_prefix(">=") {
        (DurationFilter::Ge, r)
    } else if let Some(r) = val.strip_prefix("<=") {
        (DurationFilter::Le, r)
    } else if let Some(r) = val.strip_prefix('>') {
        (DurationFilter::Gt, r)
    } else if let Some(r) = val.strip_prefix('<') {
        (DurationFilter::Lt, r)
    } else {
        (DurationFilter::Ge, val.as_str())
    };
    if rest.is_empty() {
        return None;
    }

    let num_end = rest
        .bytes()
        .position(|b| !(b.is_ascii_digit() || b == b'.'))
        .unwrap_or(rest.len());
    let num_str = &rest[..num_end];
    let unit = rest[num_end..].to_ascii_lowercase();
    if num_str.is_empty() || num_str == "." {
        return Some(HistoryFilter::Invalid);
    }
    let Ok(num) = num_str.parse::<f64>() else {
        return Some(HistoryFilter::Invalid);
    };
    if !num.is_finite() || num < 0.0 {
        return Some(HistoryFilter::Invalid);
    }
    let mult_ms = match unit.as_str() {
        "ms" => 1.0,
        "" | "s" => 1_000.0,
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        _ => return Some(HistoryFilter::Invalid),
    };
    let ms_f = (num * mult_ms).round();
    #[allow(clippy::cast_precision_loss)]
    let max_u64 = u64::MAX as f64;
    if !ms_f.is_finite() || ms_f < 0.0 || ms_f > max_u64 {
        return Some(HistoryFilter::Invalid);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = ms_f as u64;
    Some(HistoryFilter::Duration(ctor(ms)))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::fuzzy::FuzzyScratch;
    use crate::picker::{SCOPE_DIRECTORY, SCOPE_SESSION};

    fn test_ctx() -> QueryContext<'static> {
        QueryContext {
            // 2026-06-15T12:00:00Z
            now: 1_781_524_800,
            tz_offset_secs: 0,
            current_cwd: Some("/home/alice/src/app"),
            home: Some("/home/alice"),
        }
    }

    #[test]
    fn scans_quoted_filter_values_and_escaped_spaces_without_stripping_exact_quote() {
        let q = parse_picker_query(
            r#"cwd:"~/My Projects" exit:0 'git\ commit !rm\ -rf"#,
            test_ctx(),
            true,
        );
        assert_eq!(
            q.filters,
            vec![
                HistoryFilter::Cwd(CwdFilter::Subtree("/home/alice/My Projects".to_string())),
                HistoryFilter::Exit(ExitFilter::Eq(0)),
            ]
        );
        assert_eq!(q.text_terms, vec!["'git commit", "!rm -rf"]);

        let q_single = parse_picker_query("cwd:'~/My Projects' 'git status", test_ctx(), true);
        assert_eq!(
            q_single.filters,
            vec![HistoryFilter::Cwd(CwdFilter::Subtree(
                "/home/alice/My Projects".to_string()
            ))]
        );
        assert_eq!(q_single.text_terms, vec!["'git", "status"]);
    }

    #[test]
    fn cwd_filter_normalizes_paths_with_subtree_boundary_and_bare_substrings() {
        let pool = vec![
            "/home/alice/src".to_string(),
            "/home/alice/src/app".to_string(),
            "/home/alice/src-backup".to_string(),
            "/var/log/lumos".to_string(),
        ];

        let q_tilde = parse_picker_query("cwd:~/src", test_ctx(), true);
        let m = q_tilde.precompute_cwd_matches(&pool).expect("cwd matches");
        assert_eq!(m, vec![true, true, false, false]);

        let q_dotdot = parse_picker_query("cwd:..", test_ctx(), true);
        let m = q_dotdot
            .precompute_cwd_matches(&pool)
            .expect("dotdot matches");
        assert_eq!(m, vec![true, true, false, false]);

        let q_bare = parse_picker_query("cwd:LUMOS", test_ctx(), true);
        let m = q_bare
            .precompute_cwd_matches(&pool)
            .expect("bare substring matches");
        assert_eq!(m, vec![false, false, false, true]);
    }

    #[test]
    fn exit_filter_handles_exact_negated_comparisons_and_null_metadata() {
        let ok_exec = PickerExecution {
            timestamp: 1000,
            duration_ms: None,
            exit_code: Some(0),
            cwd_id: None,
            scope_mask: 0,
        };
        let fail_exec = PickerExecution {
            exit_code: Some(127),
            ..ok_exec
        };
        let unknown_exec = PickerExecution {
            exit_code: None,
            ..ok_exec
        };

        let q0 = parse_picker_query("exit:0", test_ctx(), true);
        assert!(q0.matches_execution(ok_exec, ScopeMode::Global, None));
        assert!(!q0.matches_execution(fail_exec, ScopeMode::Global, None));
        assert!(!q0.matches_execution(unknown_exec, ScopeMode::Global, None));

        for expr in ["exit:!0", "exit:!=0", "exit:>0", "exit:>=127"] {
            let q = parse_picker_query(expr, test_ctx(), true);
            assert!(
                !q.matches_execution(ok_exec, ScopeMode::Global, None),
                "{expr}"
            );
            assert!(
                q.matches_execution(fail_exec, ScopeMode::Global, None),
                "{expr}"
            );
            assert!(
                !q.matches_execution(unknown_exec, ScopeMode::Global, None),
                "{expr}"
            );
        }

        let q_lt = parse_picker_query("exit:<127", test_ctx(), true);
        assert!(q_lt.matches_execution(ok_exec, ScopeMode::Global, None));
        assert!(!q_lt.matches_execution(fail_exec, ScopeMode::Global, None));
    }

    #[test]
    fn after_and_before_support_iso_dates_local_offset_relative_ages_and_half_open_bounds() {
        // 2026-01-01T00:00:00Z = 1_767_225_600
        // 2026-01-02T00:00:00Z = 1_767_312_000
        let q_utc = parse_picker_query("after:2026-01-01 before:2026-01-02", test_ctx(), true);
        assert_eq!(
            q_utc.filters,
            vec![
                HistoryFilter::After(1_767_225_600),
                HistoryFilter::Before(1_767_312_000),
            ]
        );

        let at_start = PickerExecution {
            timestamp: 1_767_225_600,
            duration_ms: None,
            exit_code: None,
            cwd_id: None,
            scope_mask: 0,
        };
        let at_end = PickerExecution {
            timestamp: 1_767_312_000,
            ..at_start
        };
        let unknown_ts = PickerExecution {
            timestamp: 0,
            ..at_start
        };
        assert!(q_utc.matches_execution(at_start, ScopeMode::Global, None));
        assert!(!q_utc.matches_execution(at_end, ScopeMode::Global, None));
        assert!(!q_utc.matches_execution(unknown_ts, ScopeMode::Global, None));

        // Local offset UTC-5 (-18000s): local midnight 2026-01-01 is 2026-01-01T05:00:00Z.
        let ctx_est = QueryContext {
            tz_offset_secs: -18_000,
            ..test_ctx()
        };
        let q_local = parse_picker_query("after:2026-01-01", ctx_est, true);
        assert_eq!(q_local.filters, vec![HistoryFilter::After(1_767_243_600)]);

        // Explicit Z suffix ignores local offset.
        let q_z = parse_picker_query("after:2026-01-01T00:00:00Z", ctx_est, true);
        assert_eq!(q_z.filters, vec![HistoryFilter::After(1_767_225_600)]);

        // Relative age: 2h before now.
        let q_rel = parse_picker_query("after:2h", test_ctx(), true);
        assert_eq!(
            q_rel.filters,
            vec![HistoryFilter::After(test_ctx().now - 7_200)]
        );
    }

    #[test]
    fn duration_filter_supports_units_decimals_and_operators() {
        let q_gt = parse_picker_query("duration:>5s", test_ctx(), true);
        assert_eq!(
            q_gt.filters,
            vec![HistoryFilter::Duration(DurationFilter::Gt(5_000))]
        );

        let q_bare = parse_picker_query("duration:1.5m", test_ctx(), true);
        assert_eq!(
            q_bare.filters,
            vec![HistoryFilter::Duration(DurationFilter::Ge(90_000))]
        );

        let q_ms = parse_picker_query("duration:<=250ms", test_ctx(), true);
        assert_eq!(
            q_ms.filters,
            vec![HistoryFilter::Duration(DurationFilter::Le(250))]
        );

        let q_default_sec = parse_picker_query("duration:<2", test_ctx(), true);
        assert_eq!(
            q_default_sec.filters,
            vec![HistoryFilter::Duration(DurationFilter::Lt(2_000))]
        );
    }

    #[test]
    fn incomplete_stubs_are_noops_and_malformed_values_match_nothing() {
        for stub in [
            "cwd:",
            "exit:",
            "exit:!",
            "exit:!=",
            "exit:>",
            "exit:>=",
            "after:",
            "before:",
            "duration:",
            "duration:>",
            "duration:>=",
        ] {
            let q = parse_picker_query(stub, test_ctx(), true);
            assert!(
                q.filters.is_empty(),
                "stub {stub:?} should be a pending no-op"
            );
        }

        for bad in [
            "exit:abc",
            "after:2026-02-30",
            "after:2026-99-99",
            "before:notadate",
            "duration:5z",
        ] {
            let q = parse_picker_query(bad, test_ctx(), true);
            assert_eq!(
                q.filters,
                vec![HistoryFilter::Invalid],
                "malformed {bad:?} should yield Invalid"
            );
        }
    }

    #[test]
    fn catalog_mode_ignores_structured_filters_and_keeps_text_terms() {
        let q = parse_picker_query("cwd:~/src exit:0 kubectl get", test_ctx(), false);
        assert_eq!(q.filters, Vec::new());
        assert_eq!(q.text_terms, vec!["kubectl", "get"]);
    }

    #[test]
    fn expands_alias_on_first_text_term_including_prefix_operator() {
        let aliases = HashMap::from([("gco".to_string(), "git checkout".to_string())]);
        let mut scratch = FuzzyScratch::new();

        let q1 = parse_picker_query("cwd:~/src gco main", test_ctx(), true);
        let exp1 = q1.expand_alias_query(&aliases).expect("should expand gco");
        assert!(
            exp1.match_candidate("git checkout main", &mut scratch)
                .is_some()
        );

        let q2 = parse_picker_query("^gco main", test_ctx(), true);
        let exp2 = q2.expand_alias_query(&aliases).expect("should expand ^gco");
        assert!(
            exp2.match_candidate("git checkout main", &mut scratch)
                .is_some()
        );
        assert!(
            exp2.match_candidate("echo git checkout main", &mut scratch)
                .is_none()
        );
    }

    #[test]
    fn matches_execution_correlates_scope_mode_and_filters_on_same_run() {
        let exec = PickerExecution {
            timestamp: 1000,
            duration_ms: Some(6000),
            exit_code: Some(1),
            cwd_id: Some(0),
            scope_mask: SCOPE_DIRECTORY,
        };
        let q = parse_picker_query("exit:1 duration:>5s", test_ctx(), true);
        assert!(q.matches_execution(exec, ScopeMode::Directory, None));
        assert!(!q.matches_execution(exec, ScopeMode::Session, None));

        let exec_session = PickerExecution {
            scope_mask: SCOPE_SESSION,
            ..exec
        };
        assert!(q.matches_execution(exec_session, ScopeMode::Session, None));
    }
}
