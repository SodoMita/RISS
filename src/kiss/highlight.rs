//! Highlighting the matched characters of a result.
//!
//! Upstream: `result/Result.java` -- `displayHighlighted(normalized, text,
//! fuzzyScore, view, context)`, `getMatchedSequences` and `createSpan` -- and
//! `res/values/arrays.xml` (`resultHighlightingValues`,
//! `resultHighlightingDefault`).
//!
//! KISS re-runs the fuzzy match for each *displayed* row, not for every
//! candidate: the search loop only needs scores. [`Highlighter`] is the same
//! idea, run once per search answer over the rows that will be painted, so
//! the search loop stays allocation-free and a frame never matches anything.

use std::ops::Range;

use super::fuzzy::{FuzzyScoreV2, FuzzyScratch};
use super::normalizer::{normalize_with_result, Normalized};

/// One query's matcher, reused across the rows of one answer.
pub struct Highlighter {
    query: Normalized,
    scorer: FuzzyScoreV2,
    scratch: FuzzyScratch,
}

impl Highlighter {
    /// `normalizeWithResult(query, false)`, as the searcher normalizes it.
    pub fn new(query: &str) -> Self {
        let query = normalize_with_result(query.trim(), false);
        let scorer = FuzzyScoreV2::new(&query.code_points);
        let mut scratch = FuzzyScratch::new();
        scratch.reserve(query.len().max(32));
        Self {
            query,
            scorer,
            scratch,
        }
    }

    /// `getMatchedSequences`: the matched characters of `normalized`, as
    /// UTF-8 byte ranges of the string it was normalized from, consecutive
    /// matches merged into one range.
    ///
    /// Empty when the text does not match (an app found through its tags
    /// gets no highlight on its name -- upstream checks
    /// `getMatchedIndices().isEmpty()`).
    pub fn ranges(&mut self, normalized: &Normalized) -> Vec<Range<usize>> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let info = self
            .scorer
            .match_code_points(&normalized.code_points, &mut self.scratch);
        if !info.matched {
            return Vec::new();
        }
        let indices = &self.scratch.matched_indices;
        let Some(&first) = indices.first() else {
            return Vec::new();
        };
        let mut ranges = Vec::new();
        let mut push = |start: u32, end: u32| {
            let range =
                normalized.map_position(start as usize)..normalized.map_position(end as usize);
            // Two normalized characters can come from one source character
            // (a ligature): a match on only its first half maps to nothing.
            if !range.is_empty() {
                ranges.push(range);
            }
        };
        let mut start = first;
        let mut end = start + 1;
        for &index in &indices[1..] {
            if index == end {
                end += 1;
            } else {
                push(start, end);
                start = index;
                end = start + 1;
            }
        }
        push(start, end);
        ranges
    }
}

/// The `pref-result-highlighting` multi-select: which spans `createSpan`
/// puts on a matched sequence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HighlightStyle {
    pub color: bool,
    pub underline: bool,
    pub bold: bool,
    pub italic: bool,
}

impl HighlightStyle {
    /// `resultHighlightingDefault`: `{color}`.
    pub const DEFAULT: HighlightStyle = HighlightStyle {
        color: true,
        underline: false,
        bold: false,
        italic: false,
    };

    /// `true` when no span would be applied (the user cleared every style),
    /// in which case upstream skips the work entirely.
    pub fn is_none(&self) -> bool {
        !(self.color || self.underline || self.bold || self.italic)
    }

    /// Parse the stored value: the selected `resultHighlightingValues`,
    /// comma-separated (RISS stores a multi-select as text). Unknown words
    /// are ignored, as `createSpan` returns `null` for them.
    ///
    /// `"name,alias"` was RISS's old default for this key and named no
    /// style at all; a settings file still carrying it gets the upstream
    /// default rather than silently losing highlighting.
    pub fn parse(value: &str) -> Self {
        if value.trim() == "name,alias" {
            return Self::DEFAULT;
        }
        let mut style = HighlightStyle::default();
        for word in value.split(',').map(|w| w.trim().to_ascii_lowercase()) {
            match word.as_str() {
                "color" | "colour" => style.color = true,
                "underline" => style.underline = true,
                "bold" => style.bold = true,
                "italic" => style.italic = true,
                _ => {}
            }
        }
        style
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(query: &str, text: &str) -> Vec<Range<usize>> {
        Highlighter::new(query).ranges(&normalize_with_result(text, false))
    }

    fn marked(query: &str, text: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for range in ranges(query, text) {
            out.push_str(&text[at..range.start]);
            out.push('[');
            out.push_str(&text[range.clone()]);
            out.push(']');
            at = range.end;
        }
        out.push_str(&text[at..]);
        out
    }

    #[test]
    fn a_prefix_is_one_sequence() {
        assert_eq!(
            marked("faceb", "Facebook Messenger"),
            "[Faceb]ook Messenger"
        );
    }

    #[test]
    fn scattered_letters_are_separate_sequences() {
        assert_eq!(marked("fb", "Firefox Beta"), "[F]irefox [B]eta");
    }

    #[test]
    fn ranges_point_into_the_original_text() {
        // Normalization drops the accent and the dash; the highlight must
        // still cover the characters the user sees, whole.
        assert_eq!(marked("cafe", "Café Noir"), "[Café] Noir");
        // Consecutive in the normalized text ("visualstudio") is one
        // sequence, so the dropped dash sits inside it -- as upstream.
        assert_eq!(marked("visualst", "Visual-Studio"), "[Visual-St]udio");
        assert_eq!(marked("при", "Привет Мир"), "[При]вет Мир");
    }

    #[test]
    fn no_match_no_highlight() {
        assert!(ranges("zzz", "Firefox").is_empty());
        assert!(ranges("", "Firefox").is_empty());
        assert!(ranges("   ", "Firefox").is_empty());
    }

    #[test]
    fn one_highlighter_serves_many_rows() {
        let mut h = Highlighter::new("fi");
        let mut cut = |text: &str| {
            h.ranges(&normalize_with_result(text, false))
                .into_iter()
                .map(|r| text[r].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(cut("Files"), ["Fi"]);
        assert_eq!(cut("Firefox"), ["Fi"]);
        assert!(cut("Terminal").is_empty());
    }

    #[test]
    fn styles_parse_like_the_multi_select() {
        assert_eq!(HighlightStyle::parse("color"), HighlightStyle::DEFAULT);
        let all = HighlightStyle::parse("color, underline,BOLD,italic");
        assert!(all.color && all.underline && all.bold && all.italic);
        assert!(HighlightStyle::parse("").is_none());
        assert!(HighlightStyle::parse("sparkles").is_none());
        let underline = HighlightStyle::parse("underline");
        assert!(underline.underline && !underline.color);
    }

    #[test]
    fn the_old_riss_default_means_the_upstream_default() {
        assert_eq!(HighlightStyle::parse("name,alias"), HighlightStyle::DEFAULT);
    }
}
