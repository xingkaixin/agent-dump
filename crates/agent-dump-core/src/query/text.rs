use regex::{Regex, RegexBuilder};
use std::ops::Range;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Phrase,
    Terms,
}

struct WordMatcher {
    ascii_lower: Option<Vec<u8>>,
    // Unicode simple case folding (plus our [iIİı] rule) maps non-ASCII
    // characters only to ASCII 'i' ('İ', 'ı'), 's' ('ſ'), and 'k' ('K').
    has_non_ascii_fold: bool,
    pattern: Regex,
}

impl WordMatcher {
    fn compile(literal: &str) -> Self {
        // Python IGNORECASE includes dotted and dotless I in the same class.
        let pattern = literal
            .chars()
            .map(|c| match c {
                'i' | 'I' | 'İ' | 'ı' => "[iIİı]".into(),
                _ => regex::escape(&c.to_string()),
            })
            .collect::<String>();
        let pattern = RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .size_limit(usize::MAX)
            .build()
            .unwrap();
        let (ascii_lower, has_non_ascii_fold) = if literal.is_ascii()
            && !literal.is_empty()
        {
            let lower: Vec<u8> =
                literal.bytes().map(|b| b.to_ascii_lowercase()).collect();
            let fold = lower.iter().any(|&b| matches!(b, b'i' | b's' | b'k'));
            (Some(lower), fold)
        } else {
            (None, false)
        };
        Self {
            ascii_lower,
            has_non_ascii_fold,
            pattern,
        }
    }

    #[inline]
    fn find_in(&self, text: &str) -> Option<Range<usize>> {
        if let Some(needle) = &self.ascii_lower {
            // Every ASCII pattern char matches >= 1 UTF-8 byte even under Unicode fold.
            if text.len() < needle.len() {
                return None;
            }
            if !self.has_non_ascii_fold || text.is_ascii() {
                return find_ascii_ci(text.as_bytes(), needle);
            }
        }
        self.pattern.find(text).map(|matched| matched.range())
    }

    #[inline]
    fn is_match(&self, text: &str) -> bool {
        self.find_in(text).is_some()
    }
}

#[inline]
const fn match_ci_byte(byte: u8, lower: u8, is_alpha: bool) -> bool {
    if is_alpha {
        (byte | 0x20) == lower
    } else {
        byte == lower
    }
}

#[inline]
const fn zero_byte_mask(x: u64) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    x.wrapping_sub(LO) & !x & HI
}

fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<Range<usize>> {
    let n = needle.len();
    if n == 0 {
        return Some(0..0);
    }
    if n > haystack.len() {
        return None;
    }
    let limit = haystack.len() - n + 1;
    let first = needle[0];
    let first_alpha = first.is_ascii_alphabetic();
    let second_idx = (1..n).rfind(|&idx| needle[idx] != first).unwrap_or(n - 1);
    let second = needle[second_idx];
    let second_alpha = second.is_ascii_alphabetic();

    let first_mask = if first_alpha {
        0x2020_2020_2020_2020u64
    } else {
        0u64
    };
    let second_mask = if second_alpha {
        0x2020_2020_2020_2020u64
    } else {
        0u64
    };
    let first_splat = u64::from_ne_bytes([first; 8]);
    let second_splat = u64::from_ne_bytes([second; 8]);

    let mut i = 0;
    while i + 8 <= limit {
        let w0 = u64::from_ne_bytes(haystack[i..i + 8].try_into().unwrap());
        let w1 = u64::from_ne_bytes(
            haystack[i + second_idx..i + second_idx + 8]
                .try_into()
                .unwrap(),
        );
        let eq0 = zero_byte_mask((w0 | first_mask) ^ first_splat);
        let eq1 = zero_byte_mask((w1 | second_mask) ^ second_splat);
        if (eq0 & eq1) != 0 {
            for offset in 0..8 {
                let pos = i + offset;
                if match_ci_byte(haystack[pos], first, first_alpha)
                    && match_ci_byte(
                        haystack[pos + second_idx],
                        second,
                        second_alpha,
                    )
                    && (n <= 2
                        || haystack[pos + 1..pos + n]
                            .eq_ignore_ascii_case(&needle[1..]))
                {
                    return Some(pos..pos + n);
                }
            }
        }
        i += 8;
    }
    while i < limit {
        if match_ci_byte(haystack[i], first, first_alpha)
            && match_ci_byte(haystack[i + second_idx], second, second_alpha)
            && (n <= 2
                || haystack[i + 1..i + n].eq_ignore_ascii_case(&needle[1..]))
        {
            return Some(i..i + n);
        }
        i += 1;
    }
    None
}

pub struct TextQuery {
    pub mode: Mode,
    pub literals: Vec<String>,
    patterns: Vec<WordMatcher>,
    has_spaced_literal: bool,
    prefilter_words: Vec<WordMatcher>,
}

pub struct Evidence {
    pub snippet: String,
    pub title_matches: bool,
}

pub fn whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn normalize(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    for word in text.split(whitespace).filter(|s| !s.is_empty()) {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

fn normalize_segments(segments: &[&str]) -> String {
    let capacity: usize = segments.iter().map(|s| s.len()).sum();
    let mut normalized = String::with_capacity(capacity);
    for segment in segments {
        for word in segment.split(whitespace).filter(|s| !s.is_empty()) {
            if !normalized.is_empty() {
                normalized.push(' ');
            }
            normalized.push_str(word);
        }
    }
    normalized
}

/// Normalizes the first 48 characters away from a match, which borders the
/// text on the side the characters start from. Also reports whether more
/// normalized text follows.
fn window(chars: impl Iterator<Item = char>) -> (String, bool) {
    let mut text = String::new();
    let mut count = 0;
    let mut gap = false;
    for c in chars {
        if whitespace(c) {
            gap = true;
            continue;
        }
        for c in gap.then_some(' ').into_iter().chain([c]) {
            if count == 48 {
                return (text, true);
            }
            text.push(c);
            count += 1;
        }
        gap = false;
    }
    (text, false)
}

impl TextQuery {
    pub fn new(raw: &str, mode: Mode) -> Self {
        let normalized = normalize(raw);
        let mut literals = Vec::new();
        if !normalized.is_empty() {
            if mode == Mode::Phrase {
                literals.push(normalized);
            } else {
                for term in normalized.split(' ') {
                    if !literals.iter().any(|s| s == term) {
                        literals.push(term.to_owned());
                    }
                }
            }
        }
        let has_spaced_literal =
            literals.iter().any(|literal| literal.contains(' '));
        let patterns: Vec<_> = literals
            .iter()
            .map(|literal| WordMatcher::compile(literal))
            .collect();
        let prefilter_words = if has_spaced_literal {
            let mut words: Vec<&str> = Vec::new();
            for literal in &literals {
                for word in literal.split(' ') {
                    if !word.is_empty() && !words.contains(&word) {
                        words.push(word);
                    }
                }
            }
            words.sort_by_key(|word| std::cmp::Reverse(word.len()));
            words
                .into_iter()
                .map(WordMatcher::compile)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        Self {
            mode,
            literals,
            patterns,
            has_spaced_literal,
            prefilter_words,
        }
    }

    pub fn matches_str(&self, text: &str) -> bool {
        self.matches_segments(&[text])
    }

    pub fn matches_segments(&self, segments: &[&str]) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        if !self.has_spaced_literal {
            return self
                .patterns
                .iter()
                .all(|p| segments.iter().any(|seg| p.is_match(seg)));
        }
        if !self
            .prefilter_words
            .iter()
            .all(|w| segments.iter().any(|seg| w.is_match(seg)))
        {
            return false;
        }
        let normalized = normalize_segments(segments);
        self.patterns.iter().all(|p| p.is_match(&normalized))
    }

    pub fn find(&self, fields: &[&str]) -> Option<Evidence> {
        if self.patterns.is_empty() {
            return None;
        }
        // Literals without spaces never span whitespace, so they match the
        // raw text exactly where they match its normalized form.
        if self.has_spaced_literal {
            if !self
                .prefilter_words
                .iter()
                .all(|w| fields.iter().any(|field| w.is_match(field)))
            {
                return None;
            }
            let normalized: Vec<_> =
                fields.iter().map(|s| normalize(s)).collect();
            let normalized: Vec<_> =
                normalized.iter().map(String::as_str).collect();
            return self.evidence(&normalized);
        }
        self.evidence(fields)
    }

    fn evidence(&self, fields: &[&str]) -> Option<Evidence> {
        let mut spans: Vec<Vec<Option<Range<usize>>>> =
            vec![vec![None; self.patterns.len()]; fields.len()];
        for (term, pattern) in self.patterns.iter().enumerate() {
            let mut matched_any = false;
            for (field_idx, s) in fields.iter().enumerate() {
                if let Some(m) = pattern.find_in(s) {
                    spans[field_idx][term] = Some(m);
                    matched_any = true;
                }
            }
            if !matched_any {
                return None;
            }
        }
        let title_matches = spans
            .first()
            .is_some_and(|field| field.iter().all(Option::is_some));
        let mut ranked: Vec<_> = (0..fields.len()).collect();
        ranked.sort_by_key(|&i| {
            std::cmp::Reverse(spans[i].iter().filter(|s| s.is_some()).count())
        });
        for term in 0..self.patterns.len() {
            for &i in &ranked {
                if let Some(span) = &spans[i][term] {
                    let text = fields[i];
                    let (before, earlier) =
                        window(text[..span.start].chars().rev());
                    let (after, later) = window(text[span.end..].chars());
                    return Some(Evidence {
                        snippet: format!(
                            "{}{}**{}**{}{}",
                            if earlier { "..." } else { "" },
                            before.chars().rev().collect::<String>(),
                            &text[span.start..span.end],
                            after,
                            if later { "..." } else { "" }
                        ),
                        title_matches,
                    });
                }
            }
        }
        None
    }

    pub fn first_literal_span(&self, text: &str) -> Option<Range<usize>> {
        self.patterns
            .iter()
            .filter_map(|pattern| pattern.find_in(text))
            .min_by_key(|range| range.start)
    }

    #[inline]
    pub fn matches_any_literal(&self, text: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.is_match(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_ascii_case_folding_collisions_with_ascii_are_exact() {
        let all_non_ascii: String =
            (128u32..=0x10_FFFF).filter_map(char::from_u32).collect();
        let mut ascii_colliders = Vec::new();
        for b in 0u8..128 {
            let ch = b as char;
            let matcher = WordMatcher::compile(&ch.to_string());
            if matcher.pattern.is_match(&all_non_ascii) {
                ascii_colliders.push(ch.to_ascii_lowercase());
            }
        }
        ascii_colliders.sort_unstable();
        ascii_colliders.dedup();
        assert_eq!(ascii_colliders, vec!['i', 'k', 's']);
    }

    #[test]
    fn ascii_fast_path_and_unicode_folding_match_identically() {
        let q_i = TextQuery::new("item", Mode::Phrase);
        assert!(q_i.matches_str("İstanbul İtem"));
        assert!(q_i.matches_str("ıtem"));
        assert!(q_i.matches_str("ITEM"));
        assert!(!q_i.matches_str("other"));

        let q_k = TextQuery::new("kelvin", Mode::Phrase);
        assert!(q_k.matches_str("\u{212a}elvin"));
        assert!(q_k.matches_str("KELVIN"));

        let q_s = TextQuery::new("short", Mode::Phrase);
        assert!(q_s.matches_str("\u{017f}hort"));
        assert!(q_s.matches_str("SHORT"));

        let q_phrase = TextQuery::new("alpha   beta", Mode::Phrase);
        assert!(q_phrase.matches_segments(&["prefix alpha", "beta suffix"]));
        assert!(!q_phrase.matches_segments(&["beta", "alpha"]));
        assert!(q_phrase.find(&["prefix\tALPHA\n\nBETA suffix"]).is_some());
        assert!(q_phrase.find(&["alpha", "beta"]).is_none());

        let q_cjk = TextQuery::new("中文 匹配", Mode::Phrase);
        assert!(q_cjk.matches_segments(&["前缀 中文", "匹配 后缀"]));
        assert!(!q_cjk.matches_segments(&["前缀 中文", "其他"]));
    }
}
