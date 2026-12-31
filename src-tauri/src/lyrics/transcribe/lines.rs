//! Recognized words to lyric lines, and lines to enhanced LRC text (the
//! stored form, which the lyrics parser and the editor both read).
//!
//! Speech recognition hands back segments of timed words. A new line starts
//! at each segment, at a pause in the singing, and when a line runs long.
//! Sound descriptions ("[Music]", "(upbeat music)") and music symbols are
//! dropped, as are the stock phrases the recognizer invents over silence.

/// One recognized word. `text` keeps its leading space when the recognizer
/// gave one; punctuation is already attached.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Word {
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}

/// Words the recognizer grouped together (roughly a phrase or sentence),
/// and how sure it was of them on average (0 to 1) when it said.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub words: Vec<Word>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sure: Option<f32>,
}

/// One lyric line: its words, trimmed and joined with single spaces.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub start_ms: u32,
    pub end_ms: u32,
    pub words: Vec<Word>,
    /// The recognizer wasn't sure of it ([`GUESS`]).
    pub guess: bool,
}

impl Line {
    pub fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }
}

/// A silence this long ends a line.
pub const PAUSE_MS: u32 = 700;
/// A shorter silence ends a line that already has this many words.
const SOFT_PAUSE_MS: u32 = 250;
const SOFT_WORDS: usize = 8;
/// No line gets longer than this.
const MAX_WORDS: usize = 14;
/// A gap this long between lines gets an instrumental marker.
pub const GAP_MS: u32 = 6000;

/// Whole segments the recognizer makes up over music or silence.
const STOCK_PHRASES: [&str; 6] = [
    "thank you for watching",
    "thanks for watching",
    "please subscribe",
    "subtitles by",
    "you",
    "thank you",
];

/// A segment the recognizer was less sure of than this is left out: over
/// music, made-up lines come out around 0.2 to 0.4, sung ones well above.
/// Set low on purpose until the measured songs say otherwise.
pub const UNSURE: f32 = 0.35;
/// A line the recognizer was less sure of than this is shown as a guess.
/// Measured on eight songs: under it about half the words are right, from
/// 0.8 up five in six or more.
pub const GUESS: f32 = 0.7;
/// The prompt can only be read back while it's in the model's context:
/// near the start.
const ECHO_BEFORE_MS: u32 = 60_000;
/// When more than this share of the words is unsure, the song gets no
/// lyrics rather than the few lines left.
const MOSTLY_UNSURE: f32 = 0.6;
/// Words made up over music with no singing in it come out surer one by one
/// than they do as a whole. Measured: eight sung songs average 0.70 to 0.88,
/// the same kind of songs with the voice taken out mostly 0.50 to 0.67.
const SONG_UNSURE: f32 = 0.65;
/// A long song that gives next to no words has to be this sure of them.
const FEW_UNSURE: f32 = 0.8;
const FEW_WORDS: usize = 15;
const LONG_MS: u32 = 60_000;

/// Words in parentheses that describe a sound rather than a lyric.
const SOUND_WORDS: [&str; 12] = [
    "music", "instrumental", "applause", "laugh", "laughs", "laughing", "sigh", "silence", "inaudible", "noise",
    "beat", "humming",
];

/// Music notes the recognizer writes over singing or music, and the
/// replacement character older builds left where a note was split between
/// tokens.
fn is_music_symbol(c: char) -> bool {
    matches!(c, '♪' | '♫' | '♬' | '♩' | '🎵' | '🎶' | '\u{fffd}')
}

/// Stored transcription text without music symbols (saved before they were
/// dropped as the lines were made).
pub fn strip_music_symbols(text: &str) -> String {
    text.lines()
        .map(|l| {
            let t: String = l.chars().filter(|c| !is_music_symbol(*c)).collect();
            if t.len() == l.len() { t } else { t.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ") }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fold(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Drops sound descriptions, music symbols and empty words; trims each word.
fn clean_words(words: &[Word]) -> Vec<Word> {
    let mut out = Vec::new();
    // Inside a description: the closing character that ends it.
    let mut skip_until: Option<char> = None;
    // A parenthesis group being held until we know whether it's a sound.
    let mut held: Vec<Word> = Vec::new();
    for w in words {
        let text: String = w.text.chars().filter(|c| !is_music_symbol(*c)).collect();
        let text = text.trim();
        if let Some(close) = skip_until {
            if text.contains(close) {
                skip_until = None;
            }
            continue;
        }
        if text.is_empty() {
            continue;
        }
        if text.starts_with('[') || text.starts_with('*') {
            let close = if text.starts_with('[') { ']' } else { '*' };
            if !text[1..].contains(close) {
                skip_until = Some(close);
            }
            continue;
        }
        let word = Word { text: text.to_owned(), ..w.clone() };
        if !held.is_empty() || text.starts_with('(') {
            held.push(word);
            if text.contains(')') {
                let all: String = held.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
                let inner = fold(&all);
                let sound = inner.split(' ').any(|t| SOUND_WORDS.contains(&t));
                if !sound {
                    out.append(&mut held);
                }
                held.clear();
            }
            continue;
        }
        out.push(word);
    }
    // An unclosed parenthesis: keep what was sung.
    out.append(&mut held);
    out
}

fn is_stock(words: &[Word]) -> bool {
    let all: String = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let f = fold(&all);
    f.is_empty() || STOCK_PHRASES.contains(&f.as_str())
}

/// First letter up, trailing comma or full stop off (lyrics don't end lines with them).
fn tidy_line(mut words: Vec<Word>) -> Vec<Word> {
    if let Some(first) = words.first_mut() {
        let mut cs = first.text.chars();
        if let Some(c) = cs.next()
            && c.is_lowercase()
        {
            first.text = c.to_uppercase().chain(cs).collect();
        }
    }
    if let Some(last) = words.last_mut() {
        let t = last.text.trim_end_matches([',', ';', ':']);
        let t = if t.ends_with('.') && !t.ends_with("..") { &t[..t.len() - 1] } else { t };
        last.text = t.to_owned();
    }
    words.retain(|w| !w.text.is_empty());
    words
}

/// The segments worth showing: the [`sure_ones`], and none at all when the
/// song isn't very sure on the whole: that's music with nobody singing.
pub fn keep_sure(segments: Vec<Segment>, prompt: &str) -> Vec<Segment> {
    let kept = sure_ones(segments, prompt);
    let words: usize = kept.iter().map(|s| s.words.len()).sum();
    let sure = kept.iter().map(|s| s.sure.unwrap_or(1.0) * s.words.len() as f32).sum::<f32>() / words.max(1) as f32;
    let few = words < FEW_WORDS && kept.last().and_then(|s| s.words.last()).is_some_and(|w| w.end_ms > LONG_MS);
    if words > 0 && sure < if few { FEW_UNSURE } else { SONG_UNSURE } {
        tracing::warn!(words, sure, "transcription sounds made up: no lyrics");
        return Vec::new();
    }
    kept
}

/// Segments without the unsure ones and the prompt read back (the title and
/// artist the model was given, written out over music near the start); a
/// song that's mostly unsure has none. A prompt that's only the title is
/// never taken for an echo: the title is often sung.
pub fn sure_ones(segments: Vec<Segment>, prompt: &str) -> Vec<Segment> {
    let prompt = if prompt.contains(" by ") { fold(prompt) } else { String::new() };
    let echo = |seg: &Segment| {
        let all: String = seg.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        !prompt.is_empty() && seg.words.first().is_some_and(|w| w.start_ms < ECHO_BEFORE_MS) && fold(&all) == prompt
    };
    let total: usize = segments.iter().map(|s| s.words.len()).sum();
    let (kept, dropped): (Vec<Segment>, Vec<Segment>) =
        segments.into_iter().partition(|s| s.sure.is_none_or(|p| p >= UNSURE) && !echo(s));
    let unsure: usize = dropped.iter().map(|s| s.words.len()).sum();
    if total > 0 && unsure as f32 / total as f32 > MOSTLY_UNSURE {
        tracing::warn!(words = total, unsure, "transcription mostly unsure: no lyrics");
        return Vec::new();
    }
    if unsure > 0 {
        tracing::info!(words = total, unsure, "unsure lines left out");
    }
    kept
}

/// Segments to lines: a new line per segment, on a pause, or when long.
pub fn to_lines(segments: &[Segment]) -> Vec<Line> {
    let mut lines = Vec::new();
    for seg in segments {
        let words = clean_words(&seg.words);
        if is_stock(&words) {
            continue;
        }
        let guess = seg.sure.is_some_and(|p| p < GUESS);
        let mut cur: Vec<Word> = Vec::new();
        for w in words {
            if let Some(prev) = cur.last() {
                let gap = w.start_ms.saturating_sub(prev.end_ms);
                let split = gap >= PAUSE_MS || (gap >= SOFT_PAUSE_MS && cur.len() >= SOFT_WORDS) || cur.len() >= MAX_WORDS;
                if split {
                    push_line(&mut lines, std::mem::take(&mut cur), guess);
                }
            }
            cur.push(w);
        }
        push_line(&mut lines, cur, guess);
    }
    spread_piled(drop_loops(lines))
}

/// Runs of words stamped at one moment, as (from, to) in `starts`.
fn piles(starts: &[u32]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut a = 0;
    while a < starts.len() {
        let mut b = a + 1;
        while b < starts.len() && starts[b] >= starts[a] && starts[b] - starts[a] <= STUCK_MS {
            b += 1;
        }
        if b - a >= STUCK_WORDS {
            out.push((a, b));
        }
        a = b;
    }
    out
}

/// Real words all stamped at one moment, spread over the time up to the next
/// word so they light up one after another.
fn spread_piled(mut lines: Vec<Line>) -> Vec<Line> {
    let mut words: Vec<&mut Word> = lines.iter_mut().flat_map(|l| l.words.iter_mut()).collect();
    let starts: Vec<u32> = words.iter().map(|w| w.start_ms).collect();
    for (a, b) in piles(&starts) {
        let n = (b - a) as u32;
        let room = starts.get(b).filter(|s| **s > starts[a]).map_or(n * SPREAD_MS, |s| s - starts[a]);
        let each = (room / n).min(SPREAD_MS);
        for (i, w) in words[a..b].iter_mut().enumerate() {
            w.start_ms = starts[a] + i as u32 * each;
            w.end_ms = w.start_ms + each;
        }
    }
    for l in &mut lines {
        if let (Some(first), Some(last)) = (l.words.first(), l.words.last()) {
            (l.start_ms, l.end_ms) = (first.start_ms, last.end_ms.max(first.start_ms));
        }
    }
    lines
}

/// Words the recognizer stamped this close to the first of them were all
/// put at one moment.
const STUCK_MS: u32 = 50;
/// This many words in a row at one moment can't have been sung there: the
/// timing gave up.
const STUCK_WORDS: usize = 4;
/// The recognizer listens this much at a time and piles a loop's words at
/// the end: a line this long before stuck words, made only of the loop's
/// words, is part of the loop.
const LOOP_WINDOW_MS: u32 = 30_000;
/// With this many other words in the window before stuck ones, somebody was
/// singing: only the timing slipped. A loop comes over music, with next to
/// nothing around it but itself.
const SINGING_WORDS: usize = 8;
/// Real words stamped at one moment are spread out by at most this much each.
const SPREAD_MS: u32 = 350;

/// Lines without the loops the recognizer gets stuck in over music: a run
/// of words all stamped at one moment, with little sung before it, marks
/// one, and its lines go, along with the lines just before it, in the same listening, that only use the
/// loop's words (the same loop, timed better or broken into pieces). The
/// same words sung after a loop stay.
pub fn drop_loops(lines: Vec<Line>) -> Vec<Line> {
    let starts: Vec<(usize, u32)> = lines.iter().enumerate().flat_map(|(i, l)| l.words.iter().map(move |w| (i, w.start_ms))).collect();
    let at: Vec<u32> = starts.iter().map(|(_, s)| *s).collect();
    let text: Vec<String> = lines.iter().flat_map(|l| l.words.iter().map(|w| fold(&w.text))).collect();
    let mut stuck = vec![false; lines.len()];
    let runs = piles(&at);
    for &(a, b) in &runs {
        // An earlier run of stuck words isn't singing, and neither is the
        // same loop timed better.
        let timed = |i: usize| !runs.iter().any(|(a, b)| (*a..*b).contains(&i));
        let other = |i: usize| !text[a..b].contains(&text[i]);
        let sung = (0..a).filter(|&i| at[i] <= at[a] && at[a] - at[i] <= LOOP_WINDOW_MS && timed(i) && other(i)).count();
        if sung < SINGING_WORDS {
            starts[a..b].iter().for_each(|(i, _)| stuck[*i] = true);
        }
    }
    if !stuck.contains(&true) {
        return lines;
    }
    let folded: Vec<Vec<String>> = lines.iter().map(|l| fold(&l.text()).split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect()).collect();
    let looped: std::collections::HashSet<&String> = folded.iter().zip(&stuck).filter(|(_, s)| **s).flat_map(|(f, _)| f.iter()).collect();
    let repeats_loop = |i: usize| {
        let from = lines[i].start_ms;
        let near = (i + 1..lines.len()).any(|j| stuck[j] && lines[j].start_ms >= from && lines[j].start_ms - from <= LOOP_WINDOW_MS);
        near && !folded[i].is_empty() && folded[i].iter().all(|w| looped.contains(w))
    };
    let drop: Vec<bool> = (0..lines.len()).map(|i| stuck[i] || repeats_loop(i)).collect();
    let gone = drop.iter().filter(|d| **d).count();
    tracing::info!(lines = lines.len(), gone, "lines the recognizer looped on were left out");
    lines.into_iter().zip(drop).filter(|(_, d)| !d).map(|(l, _)| l).collect()
}

/// Stored transcription text (enhanced LRC) without the loops in it
/// ([`drop_loops`]), for one saved before they were left out. Text that
/// isn't all word-timed lines and gaps, or has no loop, comes back as it is.
pub fn without_loops(text: &str) -> String {
    let mut lines = Vec::new();
    for row in text.lines() {
        let row = row.trim();
        if let Some(words) = timed_words(row) {
            let words: Vec<Word> = words.into_iter().map(|(at, text)| Word { start_ms: at, end_ms: at, text }).collect();
            let (start_ms, end_ms) = (words[0].start_ms, words.last().map_or(0, |w| w.start_ms + LAST_WORD_MS));
            lines.push(Line { start_ms, end_ms, words, guess: false });
        } else if !is_gap_row(row) {
            return text.to_owned();
        }
    }
    let before = lines.len();
    let kept = drop_loops(lines);
    if kept.len() == before { text.to_owned() } else { to_lrc(&kept) }
}

/// A stored line's last word lasts about this long (only starts are kept).
const LAST_WORD_MS: u32 = 300;

/// An empty timed line (an instrumental gap) or a blank one.
fn is_gap_row(row: &str) -> bool {
    row.is_empty() || row.strip_prefix('[').and_then(|r| r.strip_suffix(']')).is_some_and(|t| parse_stamp(t).is_some())
}

fn push_line(lines: &mut Vec<Line>, words: Vec<Word>, guess: bool) {
    let words = tidy_line(words);
    let (Some(first), Some(last)) = (words.first(), words.last()) else { return };
    let (start_ms, end_ms) = (first.start_ms, last.end_ms.max(first.start_ms));
    lines.push(Line { start_ms, end_ms, words, guess });
}

/// `mm:ss.xx`.
fn stamp(ms: u32) -> String {
    let cs = ms / 10;
    format!("{:02}:{:02}.{:02}", cs / 6000, (cs / 100) % 60, cs % 100)
}

/// Lines as enhanced LRC: a line time, then a time before every word. A long
/// silence between lines gets an empty timed line (shown as a gap). Lines
/// that are guesses are named by their times in a header of their own, which
/// older versions and other players skip.
pub fn to_lrc(lines: &[Line]) -> String {
    let mut out = String::new();
    let guesses: Vec<String> = lines.iter().filter(|l| l.guess).map(|l| stamp(l.start_ms)).collect();
    if !guesses.is_empty() {
        out.push_str(&format!("[{GUESSES}:{}]\n", guesses.join(" ")));
    }
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            let prev = &lines[i - 1];
            if l.start_ms.saturating_sub(prev.end_ms) >= GAP_MS {
                out.push_str(&format!("[{}]\n", stamp(prev.end_ms + 500)));
            }
        }
        out.push_str(&format!("[{}]", stamp(l.start_ms)));
        for (j, w) in l.words.iter().enumerate() {
            if j > 0 {
                out.push(' ');
            }
            out.push_str(&format!("<{}>{}", stamp(w.start_ms), w.text));
        }
        out.push('\n');
    }
    out
}

/// The header [`to_lrc`] names guesses in.
const GUESSES: &str = "guesses";

/// Where the lines of a stored transcription that are guesses start (ms).
pub fn guesses(text: &str) -> Vec<u32> {
    let row = text.lines().next().and_then(|l| l.trim().strip_prefix('[')?.strip_suffix(']')?.strip_prefix(GUESSES)?.strip_prefix(':'));
    row.map(|r| r.split(' ').filter_map(parse_stamp).collect()).unwrap_or_default()
}

/// `mm:ss.xx` to ms.
fn parse_stamp(s: &str) -> Option<u32> {
    let (m, rest) = s.split_once(':')?;
    let (sec, cs) = rest.split_once('.').unwrap_or((rest, "0"));
    let cs: u32 = format!("{:0<2}", &cs[..cs.len().min(2)]).parse().ok()?;
    Some(m.parse::<u32>().ok()? * 60_000 + sec.parse::<u32>().ok()? * 1000 + cs * 10)
}

/// One stored line with word times: its words as (time, text).
fn timed_words(line: &str) -> Option<Vec<(u32, String)>> {
    let rest = line.strip_prefix('[')?;
    let (_, rest) = rest.split_once(']')?;
    if !rest.starts_with('<') {
        return None;
    }
    let mut out = Vec::new();
    for part in rest.split('<').skip(1) {
        let (t, text) = part.split_once('>')?;
        out.push((parse_stamp(t)?, text.trim_end().to_owned()));
    }
    (!out.is_empty()).then_some(out)
}

/// A transcription stored with the first timing (each word at its first
/// token's attention time, which is where that token ends) moved to the
/// current rule without hearing the song again: a word starts about one
/// token earlier, never before the word before it. Words stand in for
/// tokens (most sung words are one token). Gap lines and lines without word
/// times stay. None when there's nothing to move.
pub fn retime_v1(lrc: &str) -> Option<String> {
    let rows: Vec<Option<Vec<(u32, String)>>> = lrc.lines().map(timed_words).collect();
    let old: Vec<u32> = rows.iter().flatten().flatten().map(|w| w.0).collect();
    if old.is_empty() {
        return None;
    }
    let mut new = Vec::with_capacity(old.len());
    for (i, &at) in old.iter().enumerate() {
        let next = old.get(i + 1).copied().filter(|n| *n > at && n - at <= 2000);
        let len = next.map_or(250, |n| (n - at).clamp(80, 600));
        let prev = if i > 0 { old[i - 1].min(at) } else { 0 };
        new.push(at.saturating_sub((len as f32 * 0.75).round() as u32).max(prev));
    }
    let mut k = 0;
    let mut out = String::new();
    for (line, row) in lrc.lines().zip(&rows) {
        match row {
            Some(words) => {
                out.push_str(&format!("[{}]", stamp(new[k])));
                for (j, (_, text)) in words.iter().enumerate() {
                    if j > 0 {
                        out.push(' ');
                    }
                    out.push_str(&format!("<{}>{}", stamp(new[k]), text));
                    k += 1;
                }
            }
            None => out.push_str(line),
        }
        out.push('\n');
    }
    (out.trim_end() != lrc.trim_end()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plex::details::parse_lyrics_text;

    fn w(start: u32, end: u32, text: &str) -> Word {
        Word { start_ms: start, end_ms: end, text: text.into() }
    }

    fn seg(words: Vec<Word>) -> Segment {
        Segment { words, sure: None }
    }

    #[test]
    fn splits_on_segments_and_pauses() {
        let s = vec![
            seg(vec![w(1000, 1300, " the"), w(1300, 1700, " river"), w(1700, 2000, " runs,"), w(3000, 3300, " under"), w(3300, 3600, " bridges.")]),
            seg(vec![w(4000, 4400, " I"), w(4400, 4800, " count")]),
        ];
        let lines = to_lines(&s);
        let texts: Vec<String> = lines.iter().map(Line::text).collect();
        assert_eq!(texts, vec!["The river runs", "Under bridges", "I count"]);
        assert_eq!(lines[1].start_ms, 3000);
    }

    #[test]
    fn music_notes_and_broken_characters_are_dropped() {
        let s = vec![
            seg(vec![w(0, 300, " ♪"), w(300, 600, " I'm"), w(600, 900, " fine♪"), w(900, 1000, " ♫")]),
            // Only notes (music playing): no line at all.
            seg(vec![w(5000, 5300, " ♪"), w(5300, 5600, " \u{fffd}\u{fffd}"), w(5600, 5900, " ♬")]),
            seg(vec![w(9000, 9300, " \u{fffd}\u{fffd}"), w(9300, 9600, " still"), w(9600, 9900, " here")]),
        ];
        let texts: Vec<String> = to_lines(&s).iter().map(Line::text).collect();
        assert_eq!(texts, vec!["I'm fine", "Still here"]);
    }

    #[test]
    fn stored_text_from_older_builds_loses_its_notes() {
        let old = "[00:01.00]\u{fffd}\u{fffd} I'm fine \u{fffd}\u{fffd}\n[00:04.00]<00:04.00> ♪ <00:05.00> \n[00:07.00]Plain";
        assert_eq!(strip_music_symbols(old), "[00:01.00] I'm fine\n[00:04.00]<00:04.00> <00:05.00>\n[00:07.00]Plain");
        let l = parse_lyrics_text(&strip_music_symbols(old));
        assert!(l.lines.iter().all(|t| !t.contains('\u{fffd}') && !t.contains('♪')), "{:?}", l.lines);
    }

    #[test]
    fn long_lines_split_at_short_pauses_and_at_the_cap() {
        let words: Vec<Word> = (0..20u32).map(|i| w(i * 400, i * 400 + 300, " la")).collect();
        let lines = to_lines(&[seg(words)]);
        // A 100 ms gap after every word: under the soft pause, so the cap splits.
        assert_eq!(lines[0].words.len(), MAX_WORDS);
        assert_eq!(lines.len(), 2);
        let words: Vec<Word> = (0..12u32).map(|i| w(i * 600, i * 600 + 300, " oh")).collect();
        let lines = to_lines(&[seg(words)]);
        // 300 ms gaps: a line ends once it has the soft count.
        assert_eq!(lines[0].words.len(), SOFT_WORDS);
    }

    #[test]
    fn sound_descriptions_and_symbols_are_dropped_but_backing_vocals_stay() {
        let s = vec![
            seg(vec![w(0, 500, " [Music]")]),
            seg(vec![w(500, 800, " ♪"), w(800, 1000, " (upbeat"), w(1000, 1200, " music)"), w(1200, 1500, " hold"), w(1500, 1800, " on")]),
            seg(vec![w(2000, 2200, " (oh"), w(2200, 2400, " yeah)"), w(2400, 2600, " [inaudible"), w(2600, 2800, " words]")]),
            seg(vec![w(3000, 3200, " ♪"), w(3200, 3400, " Thank"), w(3400, 3600, " you"), w(3600, 3800, " for"), w(3800, 4000, " watching!")]),
        ];
        let texts: Vec<String> = to_lines(&s).iter().map(Line::text).collect();
        assert_eq!(texts, vec!["Hold on", "(oh yeah)"]);
    }

    #[test]
    fn lrc_round_trips_through_the_lyrics_parser() {
        let s = vec![
            seg(vec![w(12_340, 12_800, " hello"), w(12_800, 13_200, " world")]),
            seg(vec![w(25_000, 25_400, " again")]),
        ];
        let lrc = to_lrc(&to_lines(&s));
        assert_eq!(lrc, "[00:12.34]<00:12.34>Hello <00:12.80>world\n[00:13.70]\n[00:25.00]<00:25.00>Again\n");
        let l = parse_lyrics_text(&lrc);
        assert!(l.synced);
        assert_eq!(l.timed.len(), 3);
        assert_eq!(l.timed[0].text, "Hello world");
        assert_eq!(l.timed[0].words.len(), 2);
        assert_eq!(l.timed[0].words[1].start_ms, 12_800);
        assert_eq!(l.timed[1].text, "", "a long silence is a gap line");
        assert_eq!(l.timed[2].start_ms, 25_000);
    }

    #[test]
    fn nothing_sung_gives_no_lines() {
        assert!(to_lines(&[seg(vec![w(0, 100, " [BLANK_AUDIO]")]), seg(vec![w(200, 300, " you")])]).is_empty());
        assert_eq!(to_lrc(&[]), "");
    }

    fn sure(p: f32, words: &[&str]) -> Segment {
        Segment { words: words.iter().enumerate().map(|(i, t)| w(i as u32 * 300, i as u32 * 300 + 200, t)).collect(), sure: Some(p) }
    }

    #[test]
    fn unsure_lines_are_left_out() {
        let segs = vec![sure(0.9, &[" Hold", " on"]), sure(0.2, &[" banana", " river"]), sure(0.8, &[" to", " me", " now"])];
        let kept = keep_sure(segs, "");
        let text: Vec<String> = kept.iter().map(|s| s.words.iter().map(|w| w.text.trim()).collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(text, vec!["Hold on", "to me now"]);
        assert_eq!(keep_sure(vec![seg(vec![w(0, 100, " hi")])], "").len(), 1, "no score keeps the line");
    }

    #[test]
    fn lines_it_wasnt_sure_of_are_saved_as_guesses() {
        let words = |at: u32, t: &[&str]| t.iter().enumerate().map(|(i, t)| w(at + i as u32 * 300, at + i as u32 * 300 + 200, t)).collect::<Vec<_>>();
        let segs = [
            Segment { words: words(1_000, &[" plain", " as", " day"]), sure: Some(GUESS) },
            Segment { words: words(4_000, &[" some", " kind", " of"]), sure: Some(GUESS - 0.01) },
            Segment { words: words(7_000, &[" who", " knows"]), sure: None },
        ];
        let lines = to_lines(&segs);
        assert_eq!(lines.iter().map(|l| l.guess).collect::<Vec<_>>(), [false, true, false]);
        let lrc = to_lrc(&lines);
        assert_eq!(guesses(&lrc), [4_000]);
        // The header is no line of its own, here or in an older version.
        let read = parse_lyrics_text(&lrc);
        assert_eq!(read.lines, ["Plain as day", "Some kind of", "Who knows"]);
        assert!(!to_lrc(&lines[..1]).contains(GUESSES));
        assert!(guesses("[00:04.00]guesses").is_empty() && guesses("").is_empty());
    }

    #[test]
    fn the_line_between_sure_and_unsure() {
        let kept = keep_sure(vec![sure(UNSURE, &[" a", " b", " c"]), sure(UNSURE - 0.01, &[" d"]), sure(0.95, &[" e"; 9])], "");
        assert_eq!(kept.len(), 2, "exactly the threshold stays");
        assert_eq!(kept[0].words[0].text, " a");
    }

    #[test]
    fn a_mostly_unsure_song_gets_no_lyrics() {
        let segs = vec![sure(0.9, &[" Hey"]), sure(0.3, &[" la", " la", " la"]), sure(0.1, &[" na", " na"])];
        assert!(keep_sure(segs, "").is_empty());
    }

    #[test]
    fn the_title_read_back_is_left_out() {
        let echo = || sure(0.95, &[" Golden", " Hour", " by", " Kacey."]);
        let line = || sure(0.9, &[" Golden", " hour", " shining", " on", " me", " now", " baby", " yeah"]);
        let kept = keep_sure(vec![echo(), line()], "Golden Hour by Kacey.");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].words[2].text, " shining", "a sung line with the title stays");
        let mut late = echo();
        late.words.iter_mut().for_each(|w| w.start_ms += ECHO_BEFORE_MS);
        assert_eq!(keep_sure(vec![late, line()], "Golden Hour by Kacey.").len(), 2, "only near the start");
    }

    #[test]
    fn a_title_alone_is_never_an_echo() {
        // A compilation song: no artist in the prompt, and the chorus is the title.
        let kept = keep_sure(vec![sure(0.9, &[" Yesterday."]), sure(0.9, &[" All", " my", " troubles"])], "Yesterday.");
        assert_eq!(kept.len(), 2);
    }

    /// Paced words from `at`, `step` ms apart.
    fn paced(at: u32, step: u32, text: &str) -> Vec<Word> {
        text.split(' ').enumerate().map(|(i, t)| w(at + i as u32 * step, at + i as u32 * step + step / 2, &format!(" {t}"))).collect()
    }

    /// Words all stamped at one moment, as the recognizer leaves them when
    /// it's stuck repeating itself.
    fn stuck(at: u32, text: &str) -> Vec<Word> {
        text.split(' ').map(|t| w(at, at, &format!(" {t}"))).collect()
    }

    #[test]
    fn a_loop_stamped_at_one_moment_is_left_out() {
        let s = vec![
            // The chorus sung properly early on: it stays.
            seg(paced(2_000, 400, "be counting the stars over the harbor")),
            // The loop: piled onto the end of one listening window, then in
            // the next timed well enough in pieces split mid phrase, then
            // piled up again.
            seg([paced(39_790, 190, "we"), stuck(39_980, "will be counting the stars over the harbor")].concat()),
            seg(paced(62_540, 270, "we will")),
            seg(paced(67_250, 300, "be counting the stars over the harbor")),
            seg([paced(69_790, 190, "rolling"), stuck(69_980, "down the river by the time we add the harbor")].concat()),
            // Real singing after it, and the chorus again: both stay.
            seg(paced(137_970, 350, "lanterns in the window light the way")),
            seg(paced(141_000, 400, "be counting the stars over the harbor")),
        ];
        let texts: Vec<String> = to_lines(&s).iter().map(Line::text).collect();
        assert_eq!(
            texts,
            vec!["Be counting the stars over the harbor", "Lanterns in the window light the way", "Be counting the stars over the harbor"]
        );
    }

    #[test]
    fn words_made_up_over_plain_music_give_no_lyrics() {
        let sure = |at, text: &str, p| Segment { sure: Some(p), ..seg(paced(at, 300, text)) };
        // Each line passes alone; the song doesn't.
        let made_up: Vec<Segment> = (0..5).map(|i| sure(i * 10_000, "something nobody ever sang here", [0.5, 0.62, 0.7, 0.45, 0.66][i as usize])).collect();
        assert!(keep_sure(made_up.clone(), "").is_empty());
        // Hard to hear, but sung.
        let sung: Vec<Segment> = made_up.into_iter().map(|s| Segment { sure: s.sure.map(|p| p + 0.12), ..s }).collect();
        assert_eq!(keep_sure(sung.clone(), ""), sung);
        // Three words in a long song have to be clearer than that; in a
        // short one, or when they are, they stay.
        let few = |at, p| vec![sure(1_000, "hold on", p), sure(at, "goodbye", p)];
        assert!(keep_sure(few(90_000, 0.74), "").is_empty());
        assert_eq!(keep_sure(few(90_000, 0.9), "").len(), 2);
        assert_eq!(keep_sure(few(20_000, 0.74), "").len(), 2);
    }

    #[test]
    fn a_chorus_whose_timing_slipped_stays_and_is_spread_out() {
        let chorus = "be counting the stars over the harbor";
        let s = vec![
            seg(paced(10_000, 400, "every night the lanterns call us down to wait")),
            seg(paced(14_000, 400, chorus)),
            seg(paced(18_000, 400, chorus)),
            // The end of the piece: sung, all stamped at one moment.
            seg(stuck(22_000, chorus)),
            seg(paced(24_800, 400, "lanterns in the window")),
        ];
        let lines = to_lines(&s);
        assert_eq!(lines.len(), 5, "{lines:?}");
        let starts: Vec<u32> = lines[3].words.iter().map(|w| w.start_ms).collect();
        assert_eq!(starts, [22_000, 22_350, 22_700, 23_050, 23_400, 23_750, 24_100]);
        assert_eq!((lines[3].start_ms, lines[3].end_ms), (22_000, 24_450));
        // Less room before the next line: closer together, never past it.
        let mut tight = s;
        tight[4] = seg(paced(22_700, 400, "lanterns in the window"));
        let lines = to_lines(&tight);
        assert_eq!(lines[3].words.last().unwrap().end_ms, 22_700);
    }

    #[test]
    fn a_loop_goes_however_often_it_was_timed_well() {
        let loop_ = "be counting the stars over the harbor";
        let mut s: Vec<Segment> = (0..4).map(|i| seg(paced(40_000 + i * 5_000, 400, loop_))).collect();
        s.push(seg(stuck(62_000, loop_)));
        s.push(seg(paced(90_000, 400, "lanterns in the window")));
        let texts: Vec<String> = to_lines(&s).iter().map(Line::text).collect();
        assert_eq!(texts, ["Lanterns in the window"]);
    }

    #[test]
    fn a_fast_line_and_a_window_edge_pair_stay() {
        // Three words 20 ms apart: fast, but not stuck.
        let s = vec![seg([paced(1_000, 300, "run it"), paced(1_600, 20, "back to me")].concat()), seg(paced(5_000, 10, "oh oh"))];
        let texts: Vec<String> = to_lines(&s).iter().map(Line::text).collect();
        assert_eq!(texts, vec!["Run it back to me", "Oh oh"]);
    }

    #[test]
    fn a_saved_transcription_loses_its_loops_when_shown() {
        // As one saved before loops were left out: lines split mid phrase,
        // gaps between the loops, real lines at the end.
        let saved = "[00:06.79]<00:06.79>Over <00:06.98>we <00:06.98>will <00:06.98>be <00:06.98>counting <00:06.98>the <00:06.98>stars\n\
[00:07.48]\n\
[00:30.45]<00:30.45>We\n\
[00:31.14]\n\
[00:39.79]<00:39.79>Will <00:39.98>be <00:39.98>counting <00:39.98>the <00:39.98>stars <00:39.98>over\n\
[00:40.48]\n\
[01:02.54]<01:02.54>We <01:02.81>will\n\
[01:07.25]<01:07.25>Be <01:07.55>counting <01:07.74>the <01:07.99>stars\n\
[01:09.79]<01:09.79>Over <01:09.98>the <01:09.98>harbor <01:09.98>we <01:09.98>will\n\
[01:10.48]\n\
[02:17.97]<02:17.97>Lanterns <02:18.40>in <02:18.70>the <02:19.00>window\n\
[02:23.00]<02:23.00>Light <02:23.40>the <02:23.80>way\n";
        let shown = without_loops(saved);
        assert_eq!(shown, "[02:17.97]<02:17.97>Lanterns <02:18.40>in <02:18.70>the <02:19.00>window\n[02:23.00]<02:23.00>Light <02:23.40>the <02:23.80>way\n");
        let l = parse_lyrics_text(&shown);
        assert!(l.synced);
        assert_eq!(l.timed.len(), 2, "no gap marks left behind: {:?}", l.timed);
    }

    #[test]
    fn saved_text_without_loops_is_left_as_it_is() {
        let fine = "[00:12.34]<00:12.34>Hello <00:12.80>world\n[00:13.70]\n[00:25.00]<00:25.00>Again\n";
        assert_eq!(without_loops(fine), fine);
        let plain = "[00:01.00]No word times here\n[00:02.00]<00:02.00>a <00:02.00>b <00:02.00>c <00:02.00>d";
        assert_eq!(without_loops(plain), plain, "only all word-timed text is touched");
        assert_eq!(without_loops(""), "");
    }
}
