/// Fast multi-column case-insensitive fuzzy scorer used by the Prompt Buffer.
/// Returns `Some(score)` when every whitespace-separated token in `query` matches
/// at least one column (`primary` weighted higher than `secondary`).
pub fn fuzzy_score(query: &str, primary: &str, secondary: &str) -> Option<i32> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }

    let p_lower = primary.to_lowercase();
    let s_lower = secondary.to_lowercase();
    let mut total = 0i32;

    for token in trimmed.split_whitespace() {
        let t_lower = token.to_lowercase();
        let p_score = score_single_token(&t_lower, &p_lower).map(|s| s * 2 + 20);
        let s_score = score_single_token(&t_lower, &s_lower);

        match (p_score, s_score) {
            (Some(ps), Some(ss)) => total += ps.max(ss),
            (Some(ps), None) => total += ps,
            (None, Some(ss)) => total += ss,
            (None, None) => return None,
        }
    }

    Some(total)
}

fn score_single_token(needle: &str, haystack: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }

    // Fast path for exact / substring match.
    if haystack == needle {
        return Some(500);
    }
    if let Some(pos) = haystack.find(needle) {
        let prefix_bonus = if pos == 0 { 120 } else { 40 };
        let len_penalty = (haystack.len() as i32).min(120) / 4;
        return Some(220 + prefix_bonus - len_penalty - (pos as i32).min(60));
    }

    // Subsequence fuzzy pass over chars with boundary & contiguous-run bonuses.
    let mut n_chars = needle.chars().peekable();
    let mut current_target = n_chars.next()?;
    let mut score = 0i32;
    let mut prev_matched = false;
    let mut prev_ch = ' ';

    for (idx, hc) in haystack.chars().enumerate() {
        if hc == current_target {
            score += 12;
            if idx == 0 {
                score += 18;
            } else if is_word_boundary(prev_ch) {
                score += 14;
            }
            if prev_matched {
                score += 16;
            }
            prev_matched = true;
            match n_chars.next() {
                Some(next) => current_target = next,
                None => {
                    let len_penalty = (haystack.len() as i32).min(160) / 8;
                    return Some(score - len_penalty);
                }
            }
        } else {
            prev_matched = false;
        }
        prev_ch = hc;
    }

    None
}

fn is_word_boundary(ch: char) -> bool {
    matches!(ch, ' ' | '-' | '_' | '/' | '.' | ':' | '?' | '&' | '=')
}
