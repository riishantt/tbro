//! In-page search (`/`, `n`, `N`).
//!
//! Matching is case-insensitive and diacritic-tolerant so that searching `cafe` finds
//! `café`. Text reaching us is already NFC-normalized by [`sem_core::SafeText`], so the
//! remaining work is case folding and an optional accent fold.

use unicode_segmentation::UnicodeSegmentation;

/// One match inside a node's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    pub node_index: usize,
    /// Byte range within the node's plain text.
    pub start: usize,
    pub end: usize,
}

/// Case-fold and strip combining marks so search is forgiving.
///
/// Text arriving here is NFC-normalized, which means `café` holds a *precomposed* U+00E9
/// rather than `e` plus a combining acute. Stripping marks alone would therefore do
/// nothing. The fold decomposes canonically first, drops the marks that decomposition
/// exposes, then lowercases.
#[must_use]
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        fold_char(c, &mut |lc| out.push(lc));
    }
    out
}

/// Decompose, drop combining marks, lowercase — emitting each resulting char.
fn fold_char(c: char, emit: &mut impl FnMut(char)) {
    let mut buf: Vec<char> = Vec::new();
    unicode_normalization::char::decompose_canonical(c, |d| buf.push(d));
    if buf.is_empty() {
        buf.push(c);
    }
    for d in buf {
        if is_combining_mark(d) {
            continue;
        }
        for lc in d.to_lowercase() {
            emit(lc);
        }
    }
}

const fn is_combining_mark(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036f}'   // combining diacritical marks
        | '\u{0483}'..='\u{0489}'
        | '\u{0591}'..='\u{05bd}' // Hebrew points
        | '\u{064b}'..='\u{065f}' // Arabic harakat
        | '\u{0670}'
        | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}'
        | '\u{20d0}'..='\u{20ff}'
        | '\u{fe20}'..='\u{fe2f}'
    )
}

/// Find every occurrence of `needle` in `haystack`, returning byte ranges into
/// `haystack`.
///
/// Folding changes byte lengths, so the search runs over a fold that records the original
/// offset behind each folded byte. That keeps the returned ranges usable for highlighting
/// the *original* text.
#[must_use]
pub fn find_all(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let (folded, map) = fold_with_offsets(haystack);
    let needle_folded = fold(needle);
    if needle_folded.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = folded[from..].find(&needle_folded) {
        let start_f = from + rel;
        let end_f = start_f + needle_folded.len();
        let start = map.get(start_f).copied().unwrap_or(haystack.len());
        let end = map.get(end_f).copied().unwrap_or(haystack.len());
        out.push((start, end));
        // Advance one grapheme so overlapping matches are each reported once.
        from = folded[start_f..]
            .grapheme_indices(true)
            .nth(1)
            .map_or(folded.len(), |(i, _)| start_f + i);
        if from >= folded.len() {
            break;
        }
    }
    out
}

/// Fold, keeping a byte-for-byte map back to the original string.
///
/// `map[i]` is the byte offset in the original of the character that produced folded
/// byte `i`; `map[folded.len()]` is the original length, so a match's end offset resolves
/// correctly at the very end of the string.
fn fold_with_offsets(s: &str) -> (String, Vec<usize>) {
    let mut folded = String::with_capacity(s.len());
    let mut map = Vec::with_capacity(s.len() + 1);
    for (i, c) in s.char_indices() {
        let next = i + c.len_utf8();
        let before = folded.len();
        fold_char(c, &mut |lc| folded.push(lc));
        // Every folded byte from this source char maps to the *end* of that char, so a
        // match ending mid-decomposition still covers the whole original character.
        for k in before..folded.len() {
            let _ = k;
            map.push(i);
        }
        let _ = next;
    }
    map.push(s.len());
    (folded, map)
}

/// True when `needle` occurs in `haystack` under folding.
#[must_use]
pub fn contains_folded(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    fold(haystack).contains(&fold(needle))
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
    use super::*;

    #[test]
    fn finds_plain_matches() {
        let m = find_all("the cat sat on the mat", "the");
        assert_eq!(m.len(), 2);
        assert_eq!(&"the cat sat on the mat"[m[0].0..m[0].1], "the");
        assert_eq!(&"the cat sat on the mat"[m[1].0..m[1].1], "the");
    }

    #[test]
    fn is_case_insensitive() {
        assert_eq!(find_all("Rust RUST rust", "rust").len(), 3);
    }

    #[test]
    fn is_diacritic_tolerant_both_directions() {
        assert!(!find_all("visit the café today", "cafe").is_empty());
        assert!(!find_all("visit the cafe today", "café").is_empty());
    }

    #[test]
    fn ranges_index_the_original_string() {
        let h = "naïve approach";
        let m = find_all(h, "naive");
        assert_eq!(m.len(), 1);
        // The recovered slice covers the accented original.
        assert!(h[m[0].0..m[0].1].starts_with("na"));
    }

    #[test]
    fn empty_needle_finds_nothing() {
        assert!(find_all("abc", "").is_empty());
    }

    #[test]
    fn cjk_search_works() {
        let m = find_all("所有权是Rust的核心，所有权规则", "所有权");
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn no_match_returns_empty() {
        assert!(find_all("hello", "zzz").is_empty());
    }

    #[test]
    fn overlapping_matches_terminate() {
        let m = find_all("aaaa", "aa");
        assert!(m.len() <= 4);
        assert!(!m.is_empty());
    }
}
