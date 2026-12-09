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

/// Match a single-token or space-separated query against `candidate` (case-insensitive,
/// with exact-case, word-boundary, and consecutive-run bonuses).
///
/// When `query` contains whitespace, each token must match somewhere in `candidate` (any order).
/// Returns `None` if any token fails to match as a subsequence.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            positions: Vec::new(),
        });
    }
    if candidate.is_empty() {
        return None;
    }

    let cand_chars: Vec<char> = candidate.chars().take(MAX_DP_CANDIDATE_CHARS).collect();
    let cand_lower: Vec<char> = cand_chars.iter().map(char::to_ascii_lowercase).collect();
    let bonuses = compute_bonuses(&cand_chars);

    if tokens.len() == 1 {
        let mut m = score_single_token(tokens[0], &cand_chars, &cand_lower, &bonuses, 0)?;
        m.score -= length_penalty(cand_chars.len());
        return Some(m);
    }

    let mut total_score = 0i32;
    let mut all_positions: Vec<usize> = Vec::new();
    for tok in &tokens {
        let m = score_single_token(tok, &cand_chars, &cand_lower, &bonuses, 0)?;
        total_score += m.score;
        all_positions.extend(m.positions);
    }
    all_positions.sort_unstable();
    all_positions.dedup();
    total_score -= length_penalty(cand_chars.len());
    Some(FuzzyMatch {
        score: total_score,
        positions: all_positions,
    })
}

/// Match `query` against `candidate` preserving token order for inline fuzzy suggestions
/// (e.g. `kugesec` or `ku g sec` -> `kubectl get secret`).
///
/// Returns `None` when the match is too weak or scattered to be a trustworthy inline guess.
pub fn fuzzy_match_inline(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let trimmed = query.trim();
    let non_space_len = trimmed.chars().filter(|c| !c.is_whitespace()).count();
    if non_space_len < 3 || candidate.is_empty() {
        return None;
    }
    if candidate.eq_ignore_ascii_case(trimmed) || candidate.starts_with(trimmed) {
        return None;
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let cand_chars: Vec<char> = candidate.chars().take(MAX_DP_CANDIDATE_CHARS).collect();
    let cand_lower: Vec<char> = cand_chars.iter().map(char::to_ascii_lowercase).collect();
    let bonuses = compute_bonuses(&cand_chars);

    let mut total_score = 0i32;
    let mut positions = Vec::with_capacity(non_space_len);
    let mut start_idx = 0usize;

    for tok in &tokens {
        let m = score_single_token(tok, &cand_chars, &cand_lower, &bonuses, start_idx)?;
        let first_pos = *m.positions.first()?;
        let last_pos = *m.positions.last()?;

        // Require the first token to anchor at the start of the command (index 0) and
        // subsequent tokens to start on a word boundary so inline suggestions stay crisp.
        if start_idx == 0 {
            if first_pos != 0 {
                return None;
            }
        } else if bonuses[first_pos] < BONUS_WORD_START {
            return None;
        }

        // Reject wild jumps across separators into the middle of another word or skipping
        // an entire whitespace-separated word inside a single query token.
        for pair in m.positions.windows(2) {
            if !gap_is_clean(&cand_chars, &bonuses, pair[0], pair[1]) {
                return None;
            }
        }

        total_score += m.score;
        positions.extend(m.positions);
        start_idx = last_pos + 1;
    }

    // Quality gate: require a strong per-character score (word boundaries / consecutive runs)
    // rather than scattered single letters across a long line.
    let q_len_i32 = i32::try_from(non_space_len).unwrap_or(i32::MAX);
    let min_required = q_len_i32 * 22;
    if total_score < min_required {
        return None;
    }

    let boundary_or_run_hits = count_strong_hits(&positions, &bonuses);
    if boundary_or_run_hits * 2 < non_space_len {
        return None;
    }

    total_score -= length_penalty(cand_chars.len());
    Some(FuzzyMatch {
        score: total_score,
        positions,
    })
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

fn compute_bonuses(chars: &[char]) -> Vec<i32> {
    let mut bonuses = vec![0i32; chars.len()];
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
    bonuses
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

/// Optimal subsequence alignment using O(Q * C) dynamic programming.
#[allow(clippy::too_many_lines)]
fn score_single_token(
    token: &str,
    cand_chars: &[char],
    cand_lower: &[char],
    bonuses: &[i32],
    start_idx: usize,
) -> Option<FuzzyMatch> {
    const NEG_INF: i32 = i32::MIN / 4;

    let q_chars: Vec<char> = token.chars().collect();
    let q_len = q_chars.len();
    if q_len == 0 || start_idx >= cand_chars.len() {
        return None;
    }
    let q_lower: Vec<char> = q_chars.iter().map(char::to_ascii_lowercase).collect();
    if !is_subsequence(&q_lower, cand_lower, start_idx) {
        return None;
    }

    let c_slice = &cand_chars[start_idx..];
    let c_lower = &cand_lower[start_idx..];
    let b_slice = &bonuses[start_idx..];
    let c_len = c_slice.len();

    // dp_match[qi][ci]: best score matching q[0..=qi] ending at c[ci]
    // dp_best[qi][ci]: best score matching q[0..=qi] ending at or before c[ci]
    let mut dp_match = vec![NEG_INF; q_len * c_len];
    let mut dp_best = vec![NEG_INF; q_len * c_len];
    let mut prev_pos = vec![usize::MAX; q_len * c_len];

    for qi in 0..q_len {
        let mut best_so_far = NEG_INF;
        let mut best_idx = usize::MAX;

        for ci in 0..c_len {
            let cell = qi * c_len + ci;
            if c_lower[ci] == q_lower[qi] {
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
                    // Option A: consecutive match directly after (qi-1, ci-1).
                    let prev_consec = dp_match[(qi - 1) * c_len + (ci - 1)];
                    let consec_score = if prev_consec > NEG_INF / 2 {
                        prev_consec + base + BONUS_CONSECUTIVE
                    } else {
                        NEG_INF
                    };

                    // Option B: match after a gap from the best position for qi-1 before ci-1.
                    let gap_best = if ci >= 2 {
                        dp_best[(qi - 1) * c_len + (ci - 2)]
                    } else {
                        NEG_INF
                    };
                    let gap_score = if gap_best > NEG_INF / 2 {
                        gap_best + base + PENALTY_GAP_START
                    } else {
                        NEG_INF
                    };

                    if consec_score >= gap_score {
                        (consec_score, ci - 1)
                    } else {
                        // Find the actual argmax index for (qi-1) <= ci-2.
                        let mut argmax = ci - 2;
                        let mut max_val = NEG_INF;
                        let row_start = (qi - 1) * c_len;
                        for k in (0..=(ci - 2)).rev() {
                            let gap_ext =
                                PENALTY_GAP_EXTEND * i32::try_from(ci - 1 - k).unwrap_or(64);
                            let v = dp_match[row_start + k] + gap_ext;
                            if v > max_val {
                                max_val = v;
                                argmax = k;
                            }
                        }
                        if max_val > NEG_INF / 2 {
                            (max_val + base + PENALTY_GAP_START, argmax)
                        } else {
                            (NEG_INF, usize::MAX)
                        }
                    }
                } else {
                    (NEG_INF, usize::MAX)
                };

                dp_match[cell] = score;
                prev_pos[cell] = came_from;
                if score > best_so_far {
                    best_so_far = score;
                    best_idx = ci;
                }
            }
            dp_best[cell] = best_so_far;
        }
        let _ = best_idx;
    }

    // Find best ending position in the last row.
    let last_row = (q_len - 1) * c_len;
    let mut best_score = NEG_INF;
    let mut best_end = usize::MAX;
    for ci in 0..c_len {
        let s = dp_match[last_row + ci];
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
        cur_ci = prev_pos[qi * c_len + cur_ci];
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
            fuzzy_match_inline("man nice", "mv github/christian-deleon/neofin codecommit/")
                .is_none(),
            "must not match 'man' across 'mv github/christian'"
        );
        assert!(
            fuzzy_match_inline("clocg", "cld mcp open claude gmail").is_none(),
            "single-token query must not skip an entire word ('mcp') in the middle"
        );
    }
}
