//! Bracket matching, unmatched-bracket detection, and span post-processing.

use super::{Span, Style};

pub(super) struct BracketAnalysis {
    pub(super) pairs: Vec<(usize, usize)>,
    pub(super) unmatched: Vec<(usize, u8)>,
}

pub(super) fn analyze_brackets(brackets: &[(usize, u8)]) -> BracketAnalysis {
    let mut stack: Vec<(usize, u8)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut unmatched: Vec<(usize, u8)> = Vec::new();

    for &(idx, ch) in brackets {
        match ch {
            b'(' | b'[' | b'{' => stack.push((idx, ch)),
            b')' | b']' | b'}' => {
                let want = match ch {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if let Some(&(open_idx, open_ch)) = stack.last()
                    && open_ch == want
                {
                    stack.pop();
                    pairs.push((open_idx, idx));
                } else {
                    unmatched.push((idx, ch));
                }
            }
            _ => {}
        }
    }

    unmatched.extend(stack);
    BracketAnalysis { pairs, unmatched }
}

pub(super) fn find_matching_pair(
    pairs: &[(usize, usize)],
    brackets: &[(usize, u8)],
    cursor: usize,
) -> Option<(usize, usize)> {
    let target_pos = if brackets.iter().any(|&(idx, _)| idx == cursor) {
        cursor
    } else if cursor > 0 && brackets.iter().any(|&(idx, _)| idx == cursor - 1) {
        cursor - 1
    } else {
        return None;
    };

    pairs
        .iter()
        .copied()
        .find(|&(open, close)| open == target_pos || close == target_pos)
}

pub(super) fn overlay_single_byte(spans: Vec<Span>, idx: usize, style: &Style) -> Vec<Span> {
    let mut out = Vec::with_capacity(spans.len() + 2);
    for span in spans {
        if idx < span.range.start || idx >= span.range.end {
            out.push(span);
            continue;
        }
        if span.range.start < idx {
            out.push(Span {
                range: span.range.start..idx,
                style: span.style.clone(),
            });
        }
        out.push(Span {
            range: idx..idx + 1,
            style: style.clone(),
        });
        if idx + 1 < span.range.end {
            out.push(Span {
                range: idx + 1..span.range.end,
                style: span.style,
            });
        }
    }
    out
}

pub(super) fn merge_adjacent(spans: Vec<Span>) -> Vec<Span> {
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        if span.range.is_empty() {
            continue;
        }
        if let Some(prev) = merged.last_mut()
            && prev.range.end == span.range.start
            && prev.style == span.style
        {
            prev.range.end = span.range.end;
            continue;
        }
        merged.push(span);
    }
    merged
}
