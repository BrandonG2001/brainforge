//! Fuzzy matching for the quick switcher, command palette and autocomplete.
//!
//! A query matches a candidate when its characters appear in order, ignoring case.
//! Matches score higher when they start words, run together, and start early, so
//! `nn` ranks "New note" above "Open in new window".

// `prelude::*` brings rayon's parallel-iterator traits (`into_par_iter`) into scope.
use rayon::prelude::*;

/// Points for each matched character.
const MATCH: i32 = 16;
/// Bonus when a matched character starts a word.
const WORD_START: i32 = 12;
/// Bonus when a matched character directly follows the previous match.
const CONSECUTIVE: i32 = 10;
/// Bonus when the match starts the candidate.
const PREFIX: i32 = 20;
/// Most points lost to one gap between matched characters.
const MAX_GAP_PENALTY: i32 = 6;

/// A successful match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher is better.
    pub score: i32,
    /// Char indices of the matched characters in the candidate (for highlighting).
    pub positions: Vec<usize>,
}

/// Match `query` against `candidate`, ignoring case.
///
/// # Arguments
///
/// * `candidate` - Text to search in, e.g. a note name
/// * `query` - What the user typed; an empty query matches everything with score 0
///
/// # Returns
///
/// The score and matched positions, or `None` if the query's characters do not all
/// appear in order.
///
/// # Examples
///
/// ```
/// use brainforge_app::fuzzy::fuzzy_match;
///
/// let found = fuzzy_match("New note", "nn").unwrap();
/// assert_eq!(found.positions, [0, 4]);
/// assert!(fuzzy_match("New note", "x").is_none());
/// ```
pub fn fuzzy_match(candidate: &str, query: &str) -> Option<FuzzyMatch> {
    let wanted: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if wanted.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            positions: Vec::new(),
        });
    }
    // Lowercase char by char so indices stay aligned with the candidate's chars.
    let chars: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = chars.iter().map(|&char| lowercase(char)).collect();
    // Greedy forward pass finds where the match can end earliest ...
    let mut end = 0;
    let mut found = 0;
    for (index, &char) in lower.iter().enumerate() {
        if char == wanted[found] {
            found += 1;
            if found == wanted.len() {
                end = index;
                break;
            }
        }
    }
    if found < wanted.len() {
        return None;
    }
    // ... and a backward pass from there finds the tightest window, preferring
    // later (closer together) characters.
    let mut positions = vec![0; wanted.len()];
    let mut next = wanted.len();
    for index in (0..=end).rev() {
        if next > 0 && lower[index] == wanted[next - 1] {
            next -= 1;
            positions[next] = index;
        }
    }
    // Move characters onto word starts where that keeps the order: first later ones
    // (the window above ends as early as possible) ...
    for slot in (0..positions.len()).rev() {
        let high = positions.get(slot + 1).copied().unwrap_or(lower.len());
        let current = positions[slot];
        if !is_word_start(&chars, current)
            && let Some(better) = (current + 1..high)
                .find(|&index| lower[index] == wanted[slot] && is_word_start(&chars, index))
        {
            positions[slot] = better;
        }
    }
    // ... then earlier ones.
    for slot in 0..positions.len() {
        let low = if slot == 0 {
            0
        } else {
            positions[slot - 1] + 1
        };
        let current = positions[slot];
        if !is_word_start(&chars, current)
            && let Some(better) = (low..current)
                .find(|&index| lower[index] == wanted[slot] && is_word_start(&chars, index))
        {
            positions[slot] = better;
        }
    }
    Some(FuzzyMatch {
        score: score(&chars, &positions),
        positions,
    })
}

/// The best `limit` items for `query`, best first (ties keep input order).
///
/// # Arguments
///
/// * `items` - Candidates
/// * `text` - The text of an item to match against
/// * `query` - What the user typed
/// * `limit` - Most results returned
///
/// # Returns
///
/// Matching items with their matches
pub fn rank<T: Send>(
    items: impl IntoIterator<Item = T>,
    text: impl Fn(&T) -> &str + Sync,
    query: &str,
    limit: usize,
) -> Vec<(T, FuzzyMatch)> {
    if limit == 0 {
        return Vec::new();
    }
    let items: Vec<T> = items.into_iter().collect();
    // Each candidate is matched independently, so large lists are split across cores;
    // `enumerate` before splitting keeps the input order for tie-breaking.
    let mut ranked: Vec<(usize, T, FuzzyMatch)> = items
        .into_par_iter()
        .enumerate()
        .filter_map(|(order, item)| {
            let found = fuzzy_match(text(&item), query)?;
            Some((order, item, found))
        })
        .collect();
    let key = |entry: &(usize, T, FuzzyMatch)| (std::cmp::Reverse(entry.2.score), entry.0);
    // Partition so only the best `limit` need a full sort: O(n + limit log limit).
    if ranked.len() > limit {
        ranked.select_nth_unstable_by_key(limit - 1, key);
        ranked.truncate(limit);
    }
    ranked.sort_unstable_by_key(key);
    ranked
        .into_iter()
        .map(|(_, item, found)| (item, found))
        .collect()
}

fn lowercase(char: char) -> char {
    char.to_lowercase().next().unwrap_or(char)
}

fn is_word_start(chars: &[char], index: usize) -> bool {
    let Some(previous) = index.checked_sub(1).map(|previous| chars[previous]) else {
        return true;
    };
    let current = chars[index];
    !previous.is_alphanumeric() || (previous.is_lowercase() && current.is_uppercase())
}

fn score(chars: &[char], positions: &[usize]) -> i32 {
    let mut score = 0;
    let mut previous: Option<usize> = None;
    for &position in positions {
        score += MATCH;
        if is_word_start(chars, position) {
            score += WORD_START;
        }
        match previous {
            Some(previous) if position == previous + 1 => score += CONSECUTIVE,
            Some(previous) => score -= gap_penalty(position - previous - 1),
            None => score -= gap_penalty(position),
        }
        previous = Some(position);
    }
    if positions.first() == Some(&0) {
        score += PREFIX;
    }
    // Shorter candidates win ties: "Home" before "Homework" for "home".
    score - i32::try_from(chars.len() / 4).unwrap_or(i32::MAX)
}

fn gap_penalty(gap: usize) -> i32 {
    i32::try_from(gap).map_or(MAX_GAP_PENALTY, |gap| gap.min(MAX_GAP_PENALTY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_in_order_ignoring_case() {
        assert!(fuzzy_match("Project Plan", "PPLAN").is_some());
        assert!(fuzzy_match("Project Plan", "nalp").is_none());
        assert_eq!(fuzzy_match("abc", "").unwrap().score, 0);
        assert_eq!(fuzzy_match("ÉCOLE", "éc").unwrap().positions, [0, 1]);
    }

    #[test]
    fn prefers_word_starts_and_runs() {
        let words = fuzzy_match("open new window", "nw").unwrap();
        assert_eq!(words.positions, [5, 9]);
        let new_note = fuzzy_match("New note", "nn").unwrap();
        let other = fuzzy_match("Open in new window", "nn").unwrap();
        assert!(new_note.score > other.score);
        assert_eq!(fuzzy_match("camelCase", "cc").unwrap().positions, [0, 5]);
    }

    #[test]
    fn rank_orders_by_score_then_input_and_limits() {
        let names = ["Homework", "Home", "The home", "xyz"];

        let ranked: Vec<&str> = rank(names, |name| name, "home", 3)
            .into_iter()
            .map(|(name, _)| name)
            .collect();

        assert_eq!(ranked, ["Home", "Homework", "The home"]);
        assert!(rank(names, |name| name, "home", 0).is_empty());
        assert_eq!(rank(names, |name| name, "", 2).len(), 2);
    }
}
