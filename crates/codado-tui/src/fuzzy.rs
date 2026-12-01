//! Small fuzzy matcher used by the completion popups, the model picker and the session switcher.
//!
//! Every whitespace-separated query term must appear in order (case-insensitively) in the
//! candidate. Matches at word boundaries, consecutive runs, exact substrings and (for paths) the
//! file name score higher; shorter candidates win ties.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub score: i64,
    /// Char indices of matched characters in the candidate, ascending.
    pub positions: Vec<usize>,
}

fn is_boundary_char(c: char) -> bool {
    matches!(c, '/' | '\\' | '_' | '-' | '.' | ' ' | ':' | '@' | '(' | '[')
}

fn fold(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }
}

/// Bonus for matching the char at `i`.
fn position_bonus(cand: &[char], i: usize) -> i64 {
    if i == 0 {
        return 30;
    }
    let prev = cand[i - 1];
    let cur = cand[i];
    if is_boundary_char(prev) {
        if prev == '/' || prev == '\\' { 26 } else { 22 }
    } else if prev.is_lowercase() && cur.is_uppercase() {
        18
    } else if !prev.is_alphanumeric() && cur.is_alphanumeric() {
        14
    } else {
        0
    }
}

fn score_positions(cand: &[char], positions: &[usize], basename_start: usize) -> i64 {
    let mut score = 0i64;
    let mut prev: Option<usize> = None;
    for &p in positions {
        score += 12 + position_bonus(cand, p);
        if p >= basename_start {
            score += 6;
        }
        if let Some(q) = prev {
            if p == q + 1 {
                score += 18;
            } else {
                score -= ((p - q - 1) as i64).min(12);
            }
        }
        prev = Some(p);
    }
    score
}

fn match_term(term: &[char], cand: &[char], folded: &[char], basename_start: usize) -> Option<(i64, Vec<usize>)> {
    if term.is_empty() {
        return Some((0, Vec::new()));
    }
    if term.len() > cand.len() {
        return None;
    }
    // Forward scan for the first complete subsequence, then a backward scan from its end for
    // the tightest window (fzf v1).
    let mut ti = 0;
    let mut end = None;
    for (ci, &c) in folded.iter().enumerate() {
        if c == term[ti] {
            ti += 1;
            if ti == term.len() {
                end = Some(ci);
                break;
            }
        }
    }
    let end = end?;
    let mut ti = term.len();
    let mut start = end;
    for ci in (0..=end).rev() {
        if folded[ci] == term[ti - 1] {
            ti -= 1;
            if ti == 0 {
                start = ci;
                break;
            }
        }
    }
    let mut positions = Vec::with_capacity(term.len());
    let mut ti = 0;
    for (ci, &c) in folded.iter().enumerate().skip(start) {
        if ti < term.len() && c == term[ti] {
            positions.push(ci);
            ti += 1;
        }
    }
    let mut best = (score_positions(cand, &positions, basename_start), positions);

    // Exact substring occurrences, preferring boundary-aligned ones.
    if term.len() > 1 {
        let mut i = 0;
        while i + term.len() <= folded.len() {
            if folded[i..i + term.len()] == *term {
                let pos: Vec<usize> = (i..i + term.len()).collect();
                let s = score_positions(cand, &pos, basename_start) + 20;
                if s > best.0 {
                    best = (s, pos);
                }
            }
            i += 1;
        }
    }
    Some(best)
}

/// Matches `query` against `candidate`. An empty query matches everything with score 0.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<Match> {
    let cand: Vec<char> = candidate.chars().collect();
    let folded: Vec<char> = cand.iter().map(|&c| fold(c)).collect();
    let basename_start = cand.iter().rposition(|&c| c == '/' || c == '\\').map_or(0, |i| i + 1);
    let mut total = 0i64;
    let mut positions: Vec<usize> = Vec::new();
    let mut any = false;
    for term in query.split_whitespace() {
        any = true;
        let t: Vec<char> = term.chars().map(fold).collect();
        let (s, p) = match_term(&t, &cand, &folded, basename_start)?;
        total += s;
        positions.extend(p);
    }
    if !any {
        return Some(Match { score: 0, positions: Vec::new() });
    }
    positions.sort_unstable();
    positions.dedup();
    total -= (cand.len() as i64) / 6;
    Some(Match { score: total, positions })
}

/// Scores `items` against `query` and returns the best `limit` as `(index, match)`, best first.
/// Ties go to the shorter candidate, then the earlier index (so an empty query keeps order).
pub fn rank<'a>(query: &str, items: impl IntoIterator<Item = (usize, &'a str)>, limit: usize) -> Vec<(usize, Match)> {
    let mut scored: Vec<(usize, usize, Match)> = items
        .into_iter()
        .filter_map(|(i, s)| fuzzy_match(query, s).map(|m| (i, s.len(), m)))
        .collect();
    let empty = query.trim().is_empty();
    let cmp = |a: &(usize, usize, Match), b: &(usize, usize, Match)| {
        if empty {
            a.0.cmp(&b.0)
        } else {
            b.2.score.cmp(&a.2.score).then(a.1.cmp(&b.1)).then(a.0.cmp(&b.0))
        }
    };
    if scored.len() > limit && limit > 0 {
        scored.select_nth_unstable_by(limit - 1, cmp);
        scored.truncate(limit);
    }
    scored.sort_by(cmp);
    scored.truncate(limit);
    scored.into_iter().map(|(i, _, m)| (i, m)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_required() {
        assert!(fuzzy_match("abc", "a_b_c").is_some());
        assert!(fuzzy_match("abd", "abc").is_none());
        assert!(fuzzy_match("", "anything").is_some());
        assert!(fuzzy_match("x", "").is_none());
    }

    #[test]
    fn case_insensitive_and_unicode() {
        assert!(fuzzy_match("MAIN", "src/main.rs").is_some());
        assert!(fuzzy_match("ção", "Configuração.md").is_some());
        assert!(fuzzy_match("世界", "hello 世界.txt").is_some());
    }

    #[test]
    fn positions_are_reported() {
        let m = fuzzy_match("mr", "main.rs").unwrap();
        assert_eq!(m.positions.len(), 2);
        assert_eq!(m.positions[0], 0);
    }

    #[test]
    fn prefers_basename_and_boundaries() {
        let items = ["docs/research/main_notes.md", "src/main.rs", "crates/codado-tui/src/domain.rs"];
        let r = rank("main", items.iter().enumerate().map(|(i, s)| (i, *s)), 10);
        assert_eq!(r[0].0, 1, "{r:?}");
    }

    #[test]
    fn multi_term_queries() {
        assert!(fuzzy_match("deep flash", "deepseek/deepseek-flash").is_some());
        assert!(fuzzy_match("deep glm", "deepseek/deepseek-flash").is_none());
    }

    #[test]
    fn empty_query_keeps_order_and_limit() {
        let items = ["b", "a", "c"];
        let r = rank("", items.iter().enumerate().map(|(i, s)| (i, *s)), 2);
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn exact_substring_beats_scattered() {
        let a = fuzzy_match("test", "t_e_s_t_file").unwrap();
        let b = fuzzy_match("test", "my_test_file").unwrap();
        assert!(b.score > a.score);
    }

    #[test]
    fn rank_handles_many_items() {
        let items: Vec<String> = (0..5000).map(|i| format!("src/module_{i}/file_{i}.rs")).collect();
        let r = rank("file_42", items.iter().enumerate().map(|(i, s)| (i, s.as_str())), 20);
        assert_eq!(r.len(), 20);
        assert_eq!(items[r[0].0], "src/module_42/file_42.rs");
    }
}
