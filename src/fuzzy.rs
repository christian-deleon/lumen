//! Fast subsequence and multi-token fuzzy matcher shared by inline fuzzy suggestions
//! and the native `Ctrl+R` interactive picker.

const SCORE_MATCH: i32 = 16;
const BONUS_CONSECUTIVE: i32 = 16;
const BONUS_WORD_START: i32 = 24;
const BONUS_FIRST_CHAR: i32 = 12;
const BONUS_CAMEL_CASE: i32 = 14;
const BONUS_EXACT_CASE: i32 = 4;
const PENALTY_GAP_START: i32 = -3;
const PENALTY_GAP_EXTEND: i32 = -1;
const MAX_DP_CANDIDATE_CHARS: usize = 512;

/// Result of a fuzzy match against a candidate string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher is better.
    pub score: i32,
    /// Character indices in the candidate string that matched the query (sorted, deduplicated).
    pub positions: Vec<usize>,
}

/// Reusable scratch buffers for zero-allocation fuzzy scoring across large candidate lists.
#[derive(Debug, Default)]
pub struct FuzzyScratch {
    cand_chars: Vec<char>,
    cand_lower: Vec<char>,
    bonuses: Vec<i32>,
    dp_match: Vec<i32>,
    prev_pos: Vec<usize>,
}

impl FuzzyScratch {
    pub fn new() -> Self {
        Self::default()
    }

    fn load_candidate(&mut self, candidate: &str) {
        self.cand_chars.clear();
        self.cand_lower.clear();
        for ch in candidate.chars().take(MAX_DP_CANDIDATE_CHARS) {
            self.cand_chars.push(ch);
            self.cand_lower.push(ch.to_ascii_lowercase());
        }
        compute_bonuses_into(&self.cand_chars, &mut self.bonuses);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TermKind {
    Fuzzy,
    Exact,
    Prefix,
    Suffix,
    ExactFull,
}

#[derive(Debug, Clone)]
struct QueryToken {
    kind: TermKind,
    negated: bool,
    case_sensitive: bool,
    chars: Vec<char>,
    lower: Vec<char>,
}

/// Pre-parsed fuzzy query that can be matched against thousands of candidates without
/// re-splitting or re-allocating query tokens per candidate.
#[derive(Debug, Clone)]
pub struct PreparedQuery {
    trimmed: String,
    tokens: Vec<QueryToken>,
    non_space_len: usize,
    first_lower: Option<char>,
}

impl PreparedQuery {
    pub fn new(query: &str) -> Self {
        let trimmed = query.trim().to_string();
        let mut tokens = Vec::new();
        let mut non_space_len = 0usize;
        for tok in trimmed.split_whitespace() {
            let chars: Vec<char> = tok.chars().collect();
            let lower: Vec<char> = chars.iter().map(char::to_ascii_lowercase).collect();
            non_space_len += chars.len();
            tokens.push(QueryToken {
                kind: TermKind::Fuzzy,
                negated: false,
                case_sensitive: false,
                chars,
                lower,
            });
        }
        let first_lower = tokens.first().and_then(|t| t.lower.first().copied());
        Self {
            trimmed,
            tokens,
            non_space_len,
            first_lower,
        }
    }

    /// Build an extended-mode query from pre-scanned tokens supporting fzf-style operators:
    /// `^prefix`, `suffix$`, `^exact$`, `'exact`, and `!negate` (`!'term`, `!^prefix`,
    /// `!suffix$`, `!^exact$`).
    ///
    /// Operator tokens use per-token smart-case (case-sensitive if the token body contains an
    /// ASCII uppercase letter); plain fuzzy tokens remain case-insensitive with exact-case bonuses.
    /// Bare operator stubs (`^`, `$`, `^$`, `'`, `!`, `!^`, `!$`, `!'`, `!^$`) are ignored.
    pub fn from_extended_terms<I, S>(terms: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut tokens = Vec::new();
        let mut non_space_len = 0usize;
        for raw in terms {
            if let Some(tok) = parse_extended_token(raw.as_ref()) {
                if !tok.negated {
                    non_space_len += tok.chars.len();
                }
                tokens.push(tok);
            }
        }
        let first_lower = tokens
            .iter()
            .find(|t| !t.negated)
            .and_then(|t| t.lower.first().copied());
        Self {
            trimmed: String::new(),
            tokens,
            non_space_len,
            first_lower,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    #[must_use]
    pub fn has_positive_terms(&self) -> bool {
        self.tokens.iter().any(|t| !t.negated)
    }

    /// Match this pre-parsed query against `candidate` using reusable `scratch` buffers.
    pub fn match_candidate(
        &self,
        candidate: &str,
        scratch: &mut FuzzyScratch,
    ) -> Option<FuzzyMatch> {
        if self.tokens.is_empty() {
            return Some(FuzzyMatch {
                score: 0,
                positions: Vec::new(),
            });
        }
        let has_positive = self.has_positive_terms();
        if candidate.is_empty() {
            return (!has_positive).then(|| FuzzyMatch {
                score: 0,
                positions: Vec::new(),
            });
        }
        // Zero-allocation fast reject: every positive token must exist as a subsequence within
        // the capped candidate prefix before we materialize char/bonus/DP buffers.
        if !self
            .tokens
            .iter()
            .filter(|tok| !tok.negated)
            .all(|tok| is_subsequence_str(&tok.lower, candidate))
        {
            return None;
        }

        scratch.load_candidate(candidate);

        for tok in self.tokens.iter().filter(|t| t.negated) {
            if token_matches(tok, scratch) {
                return None;
            }
        }

        if !has_positive {
            return Some(FuzzyMatch {
                score: 0,
                positions: Vec::new(),
            });
        }

        let positive_count = self.tokens.iter().filter(|t| !t.negated).count();
        if positive_count == 1
            && let Some(tok) = self.tokens.iter().find(|t| !t.negated)
        {
            let mut m = score_token(tok, scratch)?;
            m.score -= length_penalty(scratch.cand_chars.len());
            return Some(m);
        }

        let mut total_score = 0i32;
        let mut all_positions: Vec<usize> = Vec::with_capacity(self.non_space_len);
        for tok in self.tokens.iter().filter(|t| !t.negated) {
            let m = score_token(tok, scratch)?;
            total_score += m.score;
            all_positions.extend(m.positions);
        }
        all_positions.sort_unstable();
        all_positions.dedup();
        total_score -= length_penalty(scratch.cand_chars.len());
        Some(FuzzyMatch {
            score: total_score,
            positions: all_positions,
        })
    }

    /// Match this pre-parsed query against `candidate` using inline fuzzy rules and reusable
    /// `scratch` buffers.
    pub fn match_inline(&self, candidate: &str, scratch: &mut FuzzyScratch) -> Option<FuzzyMatch> {
        if self.non_space_len < 3 || self.tokens.is_empty() || candidate.is_empty() {
            return None;
        }
        // Inline suggestions anchor the first query character at index 0 of the candidate.
        let first_cand = candidate.chars().next()?.to_ascii_lowercase();
        if Some(first_cand) != self.first_lower {
            return None;
        }
        if candidate.eq_ignore_ascii_case(&self.trimmed) || candidate.starts_with(&self.trimmed) {
            return None;
        }
        if !is_ordered_tokens_subsequence_str(&self.tokens, candidate) {
            return None;
        }

        scratch.load_candidate(candidate);

        let mut total_score = 0i32;
        let mut positions = Vec::with_capacity(self.non_space_len);
        let mut start_idx = 0usize;

        for tok in &self.tokens {
            let m = score_single_token(tok, scratch, start_idx)?;
            let first_pos = *m.positions.first()?;
            let last_pos = *m.positions.last()?;

            // Require the first token to anchor at the start of the command (index 0) and
            // subsequent tokens to start on a word boundary so inline suggestions stay crisp.
            if start_idx == 0 {
                if first_pos != 0 {
                    return None;
                }
            } else if scratch.bonuses[first_pos] < BONUS_WORD_START {
                return None;
            }

            // Reject wild jumps across separators into the middle of another word or skipping
            // an entire whitespace-separated word inside a single query token.
            for pair in m.positions.windows(2) {
                if !gap_is_clean(&scratch.cand_chars, &scratch.bonuses, pair[0], pair[1]) {
                    return None;
                }
            }

            total_score += m.score;
            positions.extend(m.positions);
            start_idx = last_pos + 1;
        }

        // Quality gate: require a strong per-character score (word boundaries / consecutive runs)
        // rather than scattered single letters across a long line.
        let q_len_i32 = i32::try_from(self.non_space_len).unwrap_or(i32::MAX);
        let min_required = q_len_i32 * 22;
        if total_score < min_required {
            return None;
        }

        let boundary_or_run_hits = count_strong_hits(&positions, &scratch.bonuses);
        if boundary_or_run_hits * 2 < self.non_space_len {
            return None;
        }

        total_score -= length_penalty(scratch.cand_chars.len());
        Some(FuzzyMatch {
            score: total_score,
            positions,
        })
    }
}

/// Match a single-token or space-separated query against `candidate` (case-insensitive,
/// with exact-case, word-boundary, and consecutive-run bonuses).
///
/// When `query` contains whitespace, each token must match somewhere in `candidate` (any order).
/// Returns `None` if any token fails to match as a subsequence.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let prepared = PreparedQuery::new(query);
    let mut scratch = FuzzyScratch::new();
    prepared.match_candidate(candidate, &mut scratch)
}

/// Match `query` against `candidate` preserving token order for inline fuzzy suggestions
/// (e.g. `kugesec` or `ku g sec` -> `kubectl get secret`).
///
/// Returns `None` when the match is too weak or scattered to be a trustworthy inline guess.
pub fn fuzzy_match_inline(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let prepared = PreparedQuery::new(query);
    let mut scratch = FuzzyScratch::new();
    prepared.match_inline(candidate, &mut scratch)
}

fn gap_is_clean(cand_chars: &[char], bonuses: &[i32], prev: usize, curr: usize) -> bool {
    if curr <= prev + 1 {
        return true;
    }
    let gap = &cand_chars[prev + 1..curr];
    if gap.iter().any(|&c| is_separator(c)) && bonuses[curr] < BONUS_CAMEL_CASE {
        return false;
    }
    let mut saw_ws = false;
    let mut saw_word_after_ws = false;
    for &ch in gap {
        if ch.is_whitespace() {
            if saw_word_after_ws {
                return false;
            }
            saw_ws = true;
        } else if saw_ws && !is_separator(ch) {
            saw_word_after_ws = true;
        }
    }
    true
}

fn count_strong_hits(positions: &[usize], bonuses: &[i32]) -> usize {
    let mut strong = 0usize;
    for (idx, &pos) in positions.iter().enumerate() {
        let is_boundary = bonuses.get(pos).copied().unwrap_or(0) >= BONUS_WORD_START;
        let is_consecutive = idx > 0 && positions[idx - 1] + 1 == pos;
        if is_boundary || is_consecutive {
            strong += 1;
        }
    }
    strong
}

fn length_penalty(cand_len: usize) -> i32 {
    i32::try_from(cand_len / 6).unwrap_or(64)
}

fn is_separator(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '/' | '-' | '_' | '.' | ':' | '=' | '|')
}

fn compute_bonuses_into(chars: &[char], bonuses: &mut Vec<i32>) {
    bonuses.clear();
    bonuses.resize(chars.len(), 0);
    for (i, &ch) in chars.iter().enumerate() {
        if i == 0 {
            bonuses[i] = BONUS_WORD_START + BONUS_FIRST_CHAR;
        } else {
            let prev = chars[i - 1];
            if is_separator(prev) && !is_separator(ch) {
                bonuses[i] = BONUS_WORD_START;
            } else if prev.is_ascii_lowercase() && ch.is_ascii_uppercase() {
                bonuses[i] = BONUS_CAMEL_CASE;
            }
        }
    }
}

fn is_subsequence_str(q_lower: &[char], candidate: &str) -> bool {
    if q_lower.is_empty() {
        return true;
    }
    let mut qi = 0usize;
    for c in candidate.chars().take(MAX_DP_CANDIDATE_CHARS) {
        if c.to_ascii_lowercase() == q_lower[qi] {
            qi += 1;
            if qi == q_lower.len() {
                return true;
            }
        }
    }
    false
}

fn is_ordered_tokens_subsequence_str(tokens: &[QueryToken], candidate: &str) -> bool {
    let mut ti = 0usize;
    let mut qi = 0usize;
    for c in candidate.chars().take(MAX_DP_CANDIDATE_CHARS) {
        let lower = c.to_ascii_lowercase();
        if lower == tokens[ti].lower[qi] {
            qi += 1;
            if qi == tokens[ti].lower.len() {
                ti += 1;
                qi = 0;
                if ti == tokens.len() {
                    return true;
                }
            }
        }
    }
    false
}

fn is_subsequence(q_lower: &[char], cand_lower: &[char], start_idx: usize) -> bool {
    let mut qi = 0usize;
    for &c in cand_lower.iter().skip(start_idx) {
        if c == q_lower[qi] {
            qi += 1;
            if qi == q_lower.len() {
                return true;
            }
        }
    }
    false
}

fn parse_extended_token(raw: &str) -> Option<QueryToken> {
    if raw.is_empty() {
        return None;
    }
    let (negated, rest) = match raw.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, raw),
    };
    if rest.is_empty() {
        return None;
    }

    let (kind, body) = if let Some(b) = rest.strip_prefix('\'') {
        (TermKind::Exact, b)
    } else if let Some(inner) = rest.strip_prefix('^').and_then(|s| s.strip_suffix('$')) {
        (TermKind::ExactFull, inner)
    } else if let Some(b) = rest.strip_prefix('^') {
        (TermKind::Prefix, b)
    } else if let Some(b) = rest.strip_suffix('$') {
        (TermKind::Suffix, b)
    } else if negated {
        (TermKind::Exact, rest)
    } else {
        (TermKind::Fuzzy, rest)
    };

    if body.is_empty() {
        return None;
    }

    let chars: Vec<char> = body.chars().collect();
    let lower: Vec<char> = chars.iter().map(char::to_ascii_lowercase).collect();
    let case_sensitive =
        (kind != TermKind::Fuzzy || negated) && chars.iter().any(char::is_ascii_uppercase);

    Some(QueryToken {
        kind,
        negated,
        case_sensitive,
        chars,
        lower,
    })
}

fn matches_slice_at(token: &QueryToken, scratch: &FuzzyScratch, start: usize) -> bool {
    let end = start + token.chars.len();
    if token.case_sensitive {
        scratch.cand_chars[start..end] == token.chars[..]
    } else {
        scratch.cand_lower[start..end] == token.lower[..]
    }
}

fn score_contiguous_at(token: &QueryToken, scratch: &FuzzyScratch, start: usize) -> i32 {
    let leading_pen = if start == 0 {
        0
    } else {
        (PENALTY_GAP_START + PENALTY_GAP_EXTEND * i32::try_from(start).unwrap_or(64)).max(-18)
    };
    let mut score = leading_pen;
    for (i, &q_ch) in token.chars.iter().enumerate() {
        let ci = start + i;
        let exact_bonus = if scratch.cand_chars[ci] == q_ch {
            BONUS_EXACT_CASE
        } else {
            0
        };
        let consec = if i > 0 { BONUS_CONSECUTIVE } else { 0 };
        score += SCORE_MATCH + scratch.bonuses[ci] + exact_bonus + consec;
    }
    score
}

fn token_matches(token: &QueryToken, scratch: &FuzzyScratch) -> bool {
    let q_len = token.chars.len();
    let c_len = scratch.cand_chars.len();
    if q_len == 0 || c_len < q_len {
        return false;
    }
    match token.kind {
        TermKind::Fuzzy => is_subsequence(&token.lower, &scratch.cand_lower, 0),
        TermKind::Prefix => matches_slice_at(token, scratch, 0),
        TermKind::Suffix => matches_slice_at(token, scratch, c_len - q_len),
        TermKind::ExactFull => c_len == q_len && matches_slice_at(token, scratch, 0),
        TermKind::Exact => {
            (0..=(c_len - q_len)).any(|start| matches_slice_at(token, scratch, start))
        }
    }
}

fn score_token(token: &QueryToken, scratch: &mut FuzzyScratch) -> Option<FuzzyMatch> {
    let q_len = token.chars.len();
    let c_len = scratch.cand_chars.len();
    if q_len == 0 || c_len < q_len {
        return None;
    }
    match token.kind {
        TermKind::Fuzzy => score_single_token(token, scratch, 0),
        TermKind::Prefix => matches_slice_at(token, scratch, 0).then(|| FuzzyMatch {
            score: score_contiguous_at(token, scratch, 0),
            positions: (0..q_len).collect(),
        }),
        TermKind::Suffix => {
            let start = c_len - q_len;
            matches_slice_at(token, scratch, start).then(|| FuzzyMatch {
                score: score_contiguous_at(token, scratch, start),
                positions: (start..c_len).collect(),
            })
        }
        TermKind::ExactFull => {
            (c_len == q_len && matches_slice_at(token, scratch, 0)).then(|| FuzzyMatch {
                score: score_contiguous_at(token, scratch, 0),
                positions: (0..q_len).collect(),
            })
        }
        TermKind::Exact => {
            let mut best: Option<(usize, i32)> = None;
            for start in 0..=(c_len - q_len) {
                if !matches_slice_at(token, scratch, start) {
                    continue;
                }
                let s = score_contiguous_at(token, scratch, start);
                if best.is_none_or(|(_, prev)| s > prev) {
                    best = Some((start, s));
                }
            }
            best.map(|(start, score)| FuzzyMatch {
                score,
                positions: (start..start + q_len).collect(),
            })
        }
    }
}

/// Optimal subsequence alignment using O(Q * C) dynamic programming with O(1) affine gap tracking.
#[allow(clippy::too_many_lines)]
fn score_single_token(
    token: &QueryToken,
    scratch: &mut FuzzyScratch,
    start_idx: usize,
) -> Option<FuzzyMatch> {
    const NEG_INF: i32 = i32::MIN / 4;

    let q_chars = &token.chars;
    let q_lower = &token.lower;
    let q_len = q_chars.len();
    if q_len == 0 || start_idx >= scratch.cand_chars.len() {
        return None;
    }
    if !is_subsequence(q_lower, &scratch.cand_lower, start_idx) {
        return None;
    }

    let c_slice = &scratch.cand_chars[start_idx..];
    let c_lower = &scratch.cand_lower[start_idx..];
    let b_slice = &scratch.bonuses[start_idx..];
    let c_len = c_slice.len();
    let total_cells = q_len * c_len;

    scratch.dp_match.clear();
    scratch.dp_match.resize(total_cells, NEG_INF);
    scratch.prev_pos.clear();
    scratch.prev_pos.resize(total_cells, usize::MAX);

    for qi in 0..q_len {
        // Track max_{0 <= k <= ci - 2} (dp_match[prev_row + k] + PENALTY_GAP_EXTEND * (ci - 1 - k))
        // in O(1) per column so the DP stays strictly O(Q * C).
        let mut best_gap_val = NEG_INF;
        let mut best_gap_idx = usize::MAX;
        let prev_row = qi.saturating_sub(1) * c_len;

        for ci in 0..c_len {
            if qi > 0 && ci >= 2 {
                if best_gap_val > NEG_INF / 2 {
                    best_gap_val += PENALTY_GAP_EXTEND;
                }
                let k_val = scratch.dp_match[prev_row + (ci - 2)];
                if k_val > NEG_INF / 2 {
                    let cand_gap = k_val + PENALTY_GAP_EXTEND;
                    if cand_gap >= best_gap_val {
                        best_gap_val = cand_gap;
                        best_gap_idx = ci - 2;
                    }
                }
            }

            if c_lower[ci] != q_lower[qi] {
                continue;
            }

            let cell = qi * c_len + ci;
            let exact_bonus = if c_slice[ci] == q_chars[qi] {
                BONUS_EXACT_CASE
            } else {
                0
            };
            let base = SCORE_MATCH + b_slice[ci] + exact_bonus;

            let (score, came_from) = if qi == 0 {
                // Penalize starting deep inside the candidate slightly.
                let leading_pen = if ci == 0 {
                    0
                } else {
                    (PENALTY_GAP_START + PENALTY_GAP_EXTEND * i32::try_from(ci).unwrap_or(64))
                        .max(-18)
                };
                (base + leading_pen, usize::MAX)
            } else if ci > 0 {
                let prev_consec = scratch.dp_match[prev_row + (ci - 1)];
                let consec_score = if prev_consec > NEG_INF / 2 {
                    prev_consec + base + BONUS_CONSECUTIVE
                } else {
                    NEG_INF
                };
                let gap_score = if best_gap_val > NEG_INF / 2 {
                    best_gap_val + base + PENALTY_GAP_START
                } else {
                    NEG_INF
                };

                if consec_score >= gap_score {
                    if consec_score > NEG_INF / 2 {
                        (consec_score, ci - 1)
                    } else {
                        (NEG_INF, usize::MAX)
                    }
                } else {
                    (gap_score, best_gap_idx)
                }
            } else {
                (NEG_INF, usize::MAX)
            };

            scratch.dp_match[cell] = score;
            scratch.prev_pos[cell] = came_from;
        }
    }

    // Find best ending position in the last row.
    let last_row = (q_len - 1) * c_len;
    let mut best_score = NEG_INF;
    let mut best_end = usize::MAX;
    for ci in 0..c_len {
        let s = scratch.dp_match[last_row + ci];
        if s > best_score {
            best_score = s;
            best_end = ci;
        }
    }
    if best_end == usize::MAX || best_score <= NEG_INF / 2 {
        return None;
    }

    let mut positions = Vec::with_capacity(q_len);
    let mut cur_ci = best_end;
    for qi in (0..q_len).rev() {
        positions.push(start_idx + cur_ci);
        cur_ci = scratch.prev_pos[qi * c_len + cur_ci];
    }
    positions.reverse();

    Some(FuzzyMatch {
        score: best_score,
        positions,
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn kugesec_matches_kubectl_get_secrets_with_word_boundary_positions() {
        let m = fuzzy_match("kugesec", "kubectl get secrets").expect("should match");
        // k(0) u(1) g(8) e(9) s(12) e(13) c(14)
        assert_eq!(m.positions, vec![0, 1, 8, 9, 12, 13, 14]);
        assert!(m.score > 100, "score should be strong: {}", m.score);
    }

    #[test]
    fn word_boundary_acronym_beats_scattered_mid_word_match() {
        let good = fuzzy_match("kugesec", "kubectl get secrets").expect("good");
        let scattered = fuzzy_match("kugesec", "xkxuxgxxexxsxxexxc").expect("scattered");
        assert!(
            good.score > scattered.score + 50,
            "good={} should easily beat scattered={}",
            good.score,
            scattered.score
        );
    }

    #[test]
    fn multi_token_query_matches_in_any_order_for_picker() {
        let m = fuzzy_match("sec kube", "kubectl get secrets -n prod").expect("match");
        assert!(m.positions.contains(&0)); // 'k' of kubectl
        assert!(m.positions.contains(&12)); // 's' of secrets
    }

    #[test]
    fn empty_query_matches_everything_with_zero_score() {
        let m = fuzzy_match("", "git status").expect("empty matches");
        assert_eq!(m.score, 0);
        assert_eq!(m.positions, Vec::<usize>::new());
    }

    #[test]
    fn non_matching_subsequence_returns_none() {
        assert!(fuzzy_match("kugesec", "git status").is_none());
        assert!(fuzzy_match("abc", "ab").is_none());
    }

    #[test]
    fn inline_fuzzy_accepts_strong_abbreviations_and_multi_word_fragments() {
        assert!(fuzzy_match_inline("kugesec", "kubectl get secrets").is_some());
        assert!(fuzzy_match_inline("ku g sec", "kubectl get secrets").is_some());
        assert!(fuzzy_match_inline("flreck", "flux reconcile kustomization").is_some());
        assert!(fuzzy_match_inline("gstat", "git status").is_some());
    }

    #[test]
    fn inline_fuzzy_rejects_short_queries_and_weak_scattered_noise() {
        // Too short (<3 non-space chars).
        assert!(fuzzy_match_inline("kg", "kubectl get").is_none());
        // Wildly scattered single letters across an unrelated long command.
        assert!(
            fuzzy_match_inline(
                "xyz",
                "export MY_LONG_VAR=1 && echo hello_y_world && tar -czf archive.tar.gz ."
            )
            .is_none()
        );
        // Exact prefix or identical string should not be returned as a fuzzy replacement.
        assert!(fuzzy_match_inline("kubectl", "kubectl").is_none());
    }

    #[test]
    fn inline_fuzzy_enforces_token_order_for_spaced_queries() {
        assert!(fuzzy_match_inline("ku g sec", "kubectl get secrets").is_some());
        assert!(fuzzy_match_inline("sec ku", "kubectl get secrets").is_none());
    }

    #[test]
    fn inline_fuzzy_rejects_mid_word_jumps_across_separators_and_skipped_words() {
        assert!(
            fuzzy_match_inline("clocg", "cld mcp remove claude.ai Gmail").is_none(),
            "must not jump across 'mcp' into mid-word 'o' of 'remove'"
        );
        assert!(
            fuzzy_match_inline("man nice", "mv repos/acme/widgets archive/").is_none(),
            "must not match 'man' across 'mv repos/acme'"
        );
        assert!(
            fuzzy_match_inline("clocg", "cld mcp open claude gmail").is_none(),
            "single-token query must not skip an entire word ('mcp') in the middle"
        );
    }

    #[test]
    fn prepared_query_with_reused_scratch_matches_free_functions() {
        let mut scratch = FuzzyScratch::new();
        let q = PreparedQuery::new("kugesec");
        let m1 = q
            .match_candidate("kubectl get secrets", &mut scratch)
            .expect("prepared match");
        assert_eq!(
            m1,
            fuzzy_match("kugesec", "kubectl get secrets").expect("free")
        );

        let m2 = q
            .match_inline("kubectl get secrets", &mut scratch)
            .expect("prepared inline");
        assert_eq!(
            m2,
            fuzzy_match_inline("kugesec", "kubectl get secrets").expect("free inline")
        );

        let multi = PreparedQuery::new("ku g sec");
        assert_eq!(
            multi.match_inline("kubectl get secrets", &mut scratch),
            fuzzy_match_inline("ku g sec", "kubectl get secrets")
        );
        assert!(multi.match_inline("git status", &mut scratch).is_none());
    }

    #[test]
    fn extended_prefix_suffix_and_full_exact_operators() {
        let mut scratch = FuzzyScratch::new();

        let prefix = PreparedQuery::from_extended_terms(["^git"]);
        assert!(prefix.has_positive_terms());
        let m = prefix
            .match_candidate("git status", &mut scratch)
            .expect("prefix should match");
        assert_eq!(m.positions, vec![0, 1, 2]);
        assert!(
            prefix
                .match_candidate("echo git status", &mut scratch)
                .is_none()
        );

        let suffix = PreparedQuery::from_extended_terms(["main$"]);
        let m = suffix
            .match_candidate("git checkout main", &mut scratch)
            .expect("suffix should match");
        assert_eq!(m.positions, vec![13, 14, 15, 16]);
        assert!(
            suffix
                .match_candidate("git checkout main-dev", &mut scratch)
                .is_none()
        );

        let dollar_var = PreparedQuery::from_extended_terms(["$PATH"]);
        assert!(
            dollar_var
                .match_candidate("echo $PATH", &mut scratch)
                .is_some(),
            "$PATH should remain a normal fuzzy token"
        );

        let full = PreparedQuery::from_extended_terms(["^git status$"]);
        let m = full
            .match_candidate("git status", &mut scratch)
            .expect("exact full should match");
        assert_eq!(m.positions, (0..10).collect::<Vec<_>>());
        assert!(
            full.match_candidate("git status -s", &mut scratch)
                .is_none()
        );
    }

    #[test]
    fn extended_exact_substring_prefers_word_boundary_and_rejects_scattered() {
        let mut scratch = FuzzyScratch::new();
        let q = PreparedQuery::from_extended_terms(["'test"]);

        assert!(
            q.match_candidate("touch east", &mut scratch).is_none(),
            "exact substring must not match scattered subsequence"
        );
        let m = q
            .match_candidate("protest cargo test", &mut scratch)
            .expect("should match");
        // Word-boundary occurrence "test" at index 14..18 beats mid-word "protest" at 3..7.
        assert_eq!(m.positions, vec![14, 15, 16, 17]);
    }

    #[test]
    fn extended_negation_operators_exclude_without_highlighting() {
        let mut scratch = FuzzyScratch::new();

        let neg_sub = PreparedQuery::from_extended_terms(["git", "!prod"]);
        assert!(neg_sub.has_positive_terms());
        let m = neg_sub
            .match_candidate("git push origin dev", &mut scratch)
            .expect("non-prod should pass");
        assert_eq!(m.positions, vec![0, 1, 2]);
        assert!(
            neg_sub
                .match_candidate("git push origin prod", &mut scratch)
                .is_none()
        );
        // Scattered p..r..o..d must NOT be excluded by !prod.
        assert!(
            neg_sub
                .match_candidate("git pull remote origin dev", &mut scratch)
                .is_some()
        );

        let neg_prefix = PreparedQuery::from_extended_terms(["!^sudo"]);
        assert!(!neg_prefix.has_positive_terms());
        assert!(
            neg_prefix
                .match_candidate("sudo rm -rf /", &mut scratch)
                .is_none()
        );
        let m = neg_prefix
            .match_candidate("echo sudo", &mut scratch)
            .expect("mid-line sudo should not be excluded by !^sudo");
        assert_eq!(m.score, 0);
        assert_eq!(m.positions, Vec::<usize>::new());

        let neg_suffix = PreparedQuery::from_extended_terms(["!.bak$"]);
        assert!(
            neg_suffix
                .match_candidate("cp a a.bak", &mut scratch)
                .is_none()
        );
        assert!(
            neg_suffix
                .match_candidate("cp a.bak b", &mut scratch)
                .is_some()
        );

        let neg_full = PreparedQuery::from_extended_terms(["!^ls$"]);
        assert!(neg_full.match_candidate("ls", &mut scratch).is_none());
        assert!(neg_full.match_candidate("ls -la", &mut scratch).is_some());

        let neg_exact = PreparedQuery::from_extended_terms(["!'rm -rf"]);
        assert!(
            neg_exact
                .match_candidate("rm -rf tmp", &mut scratch)
                .is_none()
        );
        assert!(
            neg_exact
                .match_candidate("rm -r tmp", &mut scratch)
                .is_some()
        );
    }

    #[test]
    fn extended_operators_use_smart_case_while_plain_fuzzy_stays_case_insensitive() {
        let mut scratch = FuzzyScratch::new();

        // Lowercase operator -> case-insensitive.
        let lower_exact = PreparedQuery::from_extended_terms(["'readme"]);
        assert!(
            lower_exact
                .match_candidate("cat README.md", &mut scratch)
                .is_some()
        );

        // Uppercase in operator -> case-sensitive.
        let upper_exact = PreparedQuery::from_extended_terms(["'-D"]);
        assert!(
            upper_exact
                .match_candidate("git branch -D old", &mut scratch)
                .is_some()
        );
        assert!(
            upper_exact
                .match_candidate("git branch -d old", &mut scratch)
                .is_none()
        );

        let upper_neg = PreparedQuery::from_extended_terms(["!-V"]);
        assert!(upper_neg.match_candidate("curl -V", &mut scratch).is_none());
        assert!(upper_neg.match_candidate("curl -v", &mut scratch).is_some());

        let upper_prefix = PreparedQuery::from_extended_terms(["^Docker"]);
        assert!(
            upper_prefix
                .match_candidate("Docker ps", &mut scratch)
                .is_some()
        );
        assert!(
            upper_prefix
                .match_candidate("docker ps", &mut scratch)
                .is_none()
        );

        // Plain fuzzy token stays case-insensitive even with uppercase.
        let plain_fuzzy = PreparedQuery::from_extended_terms(["README"]);
        assert!(
            plain_fuzzy
                .match_candidate("cat readme.md", &mut scratch)
                .is_some()
        );
    }

    #[test]
    fn bare_operator_stubs_are_pending_noops() {
        let mut scratch = FuzzyScratch::new();
        for stub in ["^", "$", "^$", "'", "!", "!^", "!$", "!'", "!^$"] {
            let q = PreparedQuery::from_extended_terms([stub]);
            assert!(
                !q.has_positive_terms(),
                "stub {stub:?} should not be positive"
            );
            let m = q
                .match_candidate("git status", &mut scratch)
                .expect("stub should match everything");
            assert_eq!(m.score, 0);
            assert_eq!(m.positions, Vec::<usize>::new());
        }
    }
}
