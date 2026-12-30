//! How close written-down words are to a song's real lyrics, for measuring
//! one way of writing songs down against another on real recordings.
//!
//! Both sides are folded the way the lyrics check folds them (case,
//! accents, punctuation and filler sounds out). Section labels in the
//! lyrics ("[Chorus]", "[Verse 2: Name]") aren't sung and are left out.
//! Lyrics sites often write a repeated chorus once, so `found` (the share
//! of the lyrics' words heard, in order) matters more than the error rate.

use crate::lyrics::check::fold_text;

/// The scores for one transcription.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    /// Words in the lyrics.
    pub lyric_words: usize,
    /// Words written down.
    pub heard_words: usize,
    /// Share of the lyrics' words heard, in order (0 to 1).
    pub found: f32,
    /// Share of the written-down words that are in the lyrics, in order.
    pub right: f32,
    /// Word error rate: substitutions, insertions and deletions over the
    /// lyrics' length (can be over 1).
    pub wer: f32,
}

/// The lyrics' sung words, folded, without section labels.
pub fn lyric_words(lyrics: &str) -> Vec<String> {
    lyrics.lines().map(str::trim).filter(|l| !(l.starts_with('[') && l.ends_with(']'))).flat_map(fold_text).collect()
}

/// Score `heard` (the written-down words, as text) against `lyrics`.
pub fn score(lyrics: &str, heard: &str) -> Score {
    let want = lyric_words(lyrics);
    let got: Vec<String> = heard.lines().flat_map(fold_text).collect();
    let (n, m) = (want.len(), got.len());
    // Longest run in order, and edit distance, one row at a time.
    let mut lcs_prev = vec![0usize; m + 1];
    let mut ed_prev: Vec<usize> = (0..=m).collect();
    for i in 1..=n {
        let mut lcs = vec![0usize; m + 1];
        let mut ed = vec![i; m + 1];
        for j in 1..=m {
            let same = want[i - 1] == got[j - 1];
            lcs[j] = if same { lcs_prev[j - 1] + 1 } else { lcs_prev[j].max(lcs[j - 1]) };
            ed[j] = (ed_prev[j - 1] + usize::from(!same)).min(ed_prev[j] + 1).min(ed[j - 1] + 1);
        }
        lcs_prev = lcs;
        ed_prev = ed;
    }
    let lcs = lcs_prev[m];
    let share = |a: usize, b: usize| if b == 0 { 0.0 } else { a as f32 / b as f32 };
    Score { lyric_words: n, heard_words: m, found: share(lcs, n), right: share(lcs, m), wer: share(ed_prev[m], n) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_words_score_full_marks_whatever_the_case_and_punctuation() {
        let s = score("[Chorus]\nWatch me turn into the Marquis!\n", "watch me turn into the marquis");
        assert_eq!((s.lyric_words, s.heard_words), (6, 6));
        assert_eq!((s.found, s.right, s.wer), (1.0, 1.0, 0.0));
    }

    #[test]
    fn a_misheard_word_costs_one_error() {
        let s = score("Watch me turn into the Marquis", "Watch me turn into the market");
        assert!((s.found - 5.0 / 6.0).abs() < 1e-6);
        assert!((s.wer - 1.0 / 6.0).abs() < 1e-6);
    }

    #[test]
    fn made_up_words_lower_right_but_not_found() {
        let s = score("one two three", "one cat two cat three cat");
        assert_eq!(s.found, 1.0);
        assert!((s.right - 0.5).abs() < 1e-6);
        assert!((s.wer - 1.0).abs() < 1e-6);
    }

    #[test]
    fn nothing_heard_finds_nothing() {
        let s = score("one two", "");
        assert_eq!((s.found, s.right, s.wer), (0.0, 0.0, 1.0));
        assert_eq!(lyric_words("[Verse 1: Someone]\n\n"), Vec::<String>::new());
    }
}
