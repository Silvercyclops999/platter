//! Published words fitted to the version that was recorded.
//!
//! One unreleased song can exist in several versions: the same chorus, one
//! verse kept, another rewritten. The words people have written down are
//! often another version's, so showing them whole puts up verses nobody
//! sings here, and holding them back leaves only the speech model's guess at
//! lines somebody has already written down properly.
//!
//! So the two are put together line by line. Where the singing follows
//! written lines, the written ones show. Where it doesn't, what was heard
//! shows, marked as a guess. Written lines nobody sings here are left out.
//! Several sets of lyrics can each give the part they have.

use super::check::{self, fold_text};
use super::transcribe::align::place;
use super::transcribe::lines::Line;
use crate::plex::details::{LyricLine, LyricWord, Lyrics};

/// Words in a row that don't match, on either side, before it stops being
/// the same stretch.
const STRETCH_GAP: usize = 6;
/// A stretch has at least this many matching words...
const STRETCH_WORDS: usize = 5;
/// ...and at least this share of its words matches, on both sides.
const STRETCH_SHARE: f32 = 0.65;
/// Two texts spelled at least this much alike are one line, misheard. Two
/// unrelated lines come out around 0.3.
const ALIKE: f32 = 0.5;
/// Longer than about a line, by chance alone some of it is: this much then.
const ALIKE_LONG: f32 = 0.65;
const LINE_WORDS: usize = 10;
/// Singing leaves at least this long per word. Written lines that would have
/// to be faster weren't sung there.
const FASTEST_MS: u32 = 120;
/// A gap in the hearing is filled with written lines only when they'd be
/// sung no slower than this, or nobody can say they were sung at all.
const SLOWEST_MS: u32 = 1_500;
/// The hearing loses a line or two. More than this with nothing heard is
/// more likely a version without the verse, only its music.
const LOST_WORDS: usize = 12;
/// Left over heard words next to a written line are its own misheard end or
/// an ad-lib, not a line, when there are fewer than this.
const SCRAP_WORDS: usize = 3;

/// More heard words than written ones between two that match, by more than
/// this, are sung on top of what's written.
const EXTRA_WORDS: usize = 3;

/// Lyrics put together from written lines and heard ones.
#[derive(Debug, Clone, PartialEq)]
pub struct Fitted {
    /// Timed to this recording. Heard lines are marked `guess`.
    pub lyrics: Lyrics,
    /// Words from written lines.
    pub written: usize,
    /// Words only heard.
    pub guessed: usize,
    /// The written words of the set used most that aren't sung here.
    pub unsung: usize,
    /// The unsung ones after the last line that is.
    pub tail: usize,
    /// Written words sung more often here than written.
    pub again: usize,
    /// The set used most, as an index into the ones given.
    pub from: usize,
}

/// One heard word that counts, and which of the words as heard it is.
struct Heard {
    text: String,
    start_ms: u32,
    end_ms: u32,
    word: usize,
}

/// A written word: folded, and where it stands.
struct Written {
    text: String,
    line: usize,
    word: usize,
}

struct Set {
    lines: Vec<Vec<String>>,
    words: Vec<Written>,
}

/// Written words `l.0..=l.1` of set `set`, sung as heard words `h.0..=h.1`.
#[derive(Debug, Clone)]
struct Stretch {
    set: usize,
    h: (usize, usize),
    l: (usize, usize),
    /// (heard, written) words that are the same.
    pairs: Vec<(usize, usize)>,
}

fn set_of(l: &Lyrics) -> Set {
    let sung = super::user::sung(l);
    let text: Vec<String> = if sung.synced && !sung.timed.is_empty() { sung.timed.iter().map(|t| t.text.clone()).collect() } else { sung.lines };
    let lines: Vec<Vec<String>> =
        text.iter().map(|l| l.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).filter(|w| !w.is_empty()).collect();
    let words = lines
        .iter()
        .enumerate()
        .flat_map(|(line, ws)| {
            ws.iter().enumerate().flat_map(move |(word, w)| fold_text(w).into_iter().map(move |text| Written { text, line, word }))
        })
        .collect();
    Set { lines, words }
}

/// Where a set's words are sung, in the order sung.
fn stretches(set: usize, heard: &[&str], words: &[Written]) -> Vec<Stretch> {
    let lyric: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    let mut out: Vec<Vec<(usize, usize)>> = Vec::new();
    for (h, l) in check::runs(heard, &lyric) {
        let goes_on = out.last().and_then(|s| s.last()).is_some_and(|&(ph, pl)| l > pl && h - ph <= STRETCH_GAP + 1 && l - pl <= STRETCH_GAP + 1);
        if goes_on {
            out.last_mut().expect("just seen").push((h, l));
        } else {
            out.push(vec![(h, l)]);
        }
    }
    out.into_iter()
        .filter_map(|mut pairs| {
            close_up(&mut pairs, heard);
            stretch(set, pairs)
        })
        .collect()
}

/// A written word right after the last one that was matched with a later
/// singing of it takes the one right after too, when that's the same word
/// and the later one leads nowhere: the line ends where it's sung.
fn close_up(pairs: &mut [(usize, usize)], heard: &[&str]) {
    for i in 1..pairs.len() {
        let ((ph, pl), (h, l)) = (pairs[i - 1], pairs[i]);
        let goes_on = pairs.get(i + 1).is_some_and(|n| n.0 == h + 1);
        if l == pl + 1 && h > ph + 1 && !goes_on && heard[ph + 1] == heard[h] {
            pairs[i].0 = ph + 1;
        }
    }
}

/// The matching words as a stretch, when there are enough of them.
fn stretch(set: usize, pairs: Vec<(usize, usize)>) -> Option<Stretch> {
    let (first, last) = (*pairs.first()?, *pairs.last()?);
    let long = (last.0 - first.0).max(last.1 - first.1) + 1;
    let enough = pairs.len() >= STRETCH_WORDS && pairs.len() as f32 >= STRETCH_SHARE * long as f32;
    enough.then_some(Stretch { set, h: (first.0, last.0), l: (first.1, last.1), pairs })
}

/// The stretches to use, in the order sung, no two over the same singing:
/// the longest first, and what's left of the others around it.
fn choose(mut all: Vec<Stretch>) -> Vec<Stretch> {
    let mut out: Vec<Stretch> = Vec::new();
    // The first set wins a tie: they come best first.
    while let Some(i) = (0..all.len()).max_by_key(|&i| (all[i].pairs.len(), std::cmp::Reverse(all[i].set), std::cmp::Reverse(i))) {
        let best = all.swap_remove(i);
        let (a, b) = best.h;
        all = all
            .into_iter()
            .flat_map(|s| {
                let (before, rest): (Vec<_>, Vec<_>) = s.pairs.into_iter().partition(|p| p.0 < a);
                let after = rest.into_iter().filter(|p| p.0 > b).collect();
                [stretch(s.set, before), stretch(s.set, after)]
            })
            .flatten()
            .collect();
        out.push(best);
    }
    out.sort_by_key(|s| s.h.0);
    out
}

/// How alike two texts are spelled, 0 to 1: a misheard line still sounds,
/// and mostly spells, like the real one.
fn alike(a: &[&str], b: &[&str]) -> f32 {
    let (a, b): (Vec<char>, Vec<char>) = (a.concat().chars().collect(), b.concat().chars().collect());
    let long = a.len().max(b.len());
    if long == 0 {
        return 0.0;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut row = vec![i + 1; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            row[j + 1] = (prev[j] + usize::from(x != y)).min(prev[j + 1] + 1).min(row[j] + 1);
        }
        prev = row;
    }
    1.0 - prev[b.len()] as f32 / long as f32
}

/// Whether written words nobody was heard singing word for word were sung in
/// a gap `ms` long, going by what was heard there.
fn sung_there(written: &[&str], heard: &[&str], ms: u32) -> bool {
    let n = written.len() as u32;
    if n == 0 || ms < n * FASTEST_MS {
        return false;
    }
    // Next to nothing heard: the hearing lost it, if there was time for it.
    if heard.len() * 3 < written.len() {
        return written.len() <= LOST_WORDS && ms <= n * SLOWEST_MS;
    }
    let long = written.len().max(heard.len()) > LINE_WORDS;
    alike(written, heard) >= if long { ALIKE_LONG } else { ALIKE }
}

/// Written words in a row sung over heard words in a row.
struct Group {
    set: usize,
    h: (usize, usize),
    l: (usize, usize),
    pairs: Vec<(usize, usize)>,
}

/// The words around a stretch that belong to its first and last lines: a
/// line's start is often misheard, and showing half a line looks broken.
fn whole_lines(g: &mut Group, words: &[Written], heard: &[Heard], free: (usize, usize)) {
    let line = |i: usize| words[i].line;
    let len = |l: usize| words.iter().filter(|w| w.line == l).count();
    let missing = (0..g.l.0).rev().take_while(|&i| line(i) == line(g.l.0)).count();
    let room = heard[g.h.0].start_ms.saturating_sub(free.0.checked_sub(1).map_or(0, |i| heard[i].end_ms));
    if missing > 0 && missing * 2 <= len(line(g.l.0)) && room >= missing as u32 * FASTEST_MS {
        let from = heard[g.h.0].start_ms.saturating_sub((missing as u32 + 1) * 500);
        let took = (free.0..g.h.0).rev().take(missing + 2).take_while(|&i| heard[i].start_ms >= from).count();
        g.l.0 -= missing;
        g.h.0 -= took;
    }
    let missing = (g.l.1 + 1..words.len()).take_while(|&i| line(i) == line(g.l.1)).count();
    let room = heard.get(free.1).map_or(u32::MAX, |n| n.start_ms).saturating_sub(heard[g.h.1].end_ms);
    if missing > 0 && missing * 2 <= len(line(g.l.1)) && room >= missing as u32 * FASTEST_MS {
        let until = heard[g.h.1].end_ms.saturating_add((missing as u32 + 1) * 500);
        let took = (g.h.1 + 1..free.1).take(missing + 2).take_while(|&i| heard[i].start_ms <= until).count();
        g.l.1 += missing;
        g.h.1 += took;
    }
}

/// Written lines put on this recording's singing, `heard`, with what was
/// heard where they don't follow it. `sets`: the best first. None when too
/// little of them is sung here to be worth it.
pub fn fit(heard: &Lyrics, sets: &[&Lyrics]) -> Option<Fitted> {
    // Every word as heard, then the ones that count.
    let spoken: Vec<(usize, usize, u32, u32)> = heard
        .timed
        .iter()
        .enumerate()
        .flat_map(|(li, l)| {
            l.words.iter().enumerate().map(move |(wi, w)| {
                let end = l.words.get(wi + 1).map_or(w.start_ms + 300, |n| n.start_ms.clamp(w.start_ms + 1, w.start_ms + 1_000));
                (li, wi, w.start_ms, end)
            })
        })
        .collect();
    let words: Vec<Heard> = spoken
        .iter()
        .enumerate()
        .flat_map(|(i, &(li, wi, start_ms, end_ms))| {
            fold_text(&heard.timed[li].words[wi].text).into_iter().map(move |text| Heard { text, start_ms, end_ms, word: i })
        })
        .collect();
    if words.is_empty() {
        return None;
    }
    let said: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    let sets: Vec<Set> = sets.iter().map(|l| set_of(l)).collect();
    let chosen = choose(sets.iter().enumerate().flat_map(|(i, s)| stretches(i, &said, &s.words)).collect());

    // Stretches of one set with the lines between them, where those were
    // sung too, make one group.
    let mut groups: Vec<Group> = Vec::new();
    for (i, s) in chosen.iter().enumerate() {
        let ws = &sets[s.set].words;
        let free = (groups.last().map_or(0, |g| g.h.1 + 1), chosen.get(i + 1).map_or(words.len(), |n| n.h.0));
        let mut g = Group { set: s.set, h: s.h, l: s.l, pairs: s.pairs.clone() };
        if let Some(p) = groups.last_mut()
            && p.set == g.set
            && g.l.0 > p.l.1
        {
            let between: Vec<&str> = ws[p.l.1 + 1..g.l.0].iter().map(|w| w.text.as_str()).collect();
            let time = words[g.h.0].start_ms.saturating_sub(words[p.h.1].end_ms);
            if between.is_empty() || sung_there(&between, &said[p.h.1 + 1..g.h.0], time) {
                whole_lines(&mut g, ws, &words, free);
                (p.h.1, p.l.1) = (g.h.1, g.l.1);
                p.pairs.extend(g.pairs);
                continue;
            }
        }
        whole_lines(&mut g, ws, &words, free);
        groups.push(g);
    }
    if groups.is_empty() {
        return None;
    }

    // (start, end, line)
    let mut out: Vec<(u32, u32, LyricLine)> = Vec::new();
    let mut taken = vec![false; spoken.len()];
    let mut written = vec![0; sets.len()];
    for g in &groups {
        taken[words[g.h.0].word..=words[g.h.1].word].fill(true);
        // Something sung in between that the written lines don't have: an
        // extra line, or one repeated more often in this version.
        for p in g.pairs.windows(2) {
            let ((h, l), (nh, nl)) = (p[0], p[1]);
            let (from, to) = (words[h].word + 1, words[nh].word);
            if nh - h > nl.saturating_sub(l) + EXTRA_WORDS && from < to {
                taken[from..to].fill(false);
            }
        }
        written[g.set] += g.l.1 - g.l.0 + 1;
        let set = &sets[g.set];
        let (from, to) = (&set.words[g.l.0], &set.words[g.l.1]);
        // Whole lines keep the words that don't count too ("oh", "yeah").
        let starts = g.l.0 == 0 || set.words[g.l.0 - 1].line != from.line;
        let ends = set.words.get(g.l.1 + 1).is_none_or(|w| w.line != to.line);
        let first = if starts { 0 } else { from.word };
        let lines: Vec<Vec<String>> = (from.line..=to.line)
            .map(|l| {
                let ws = &set.lines[l];
                let until = if l == to.line && !ends { to.word + 1 } else { ws.len() };
                ws[if l == from.line { first } else { 0 }..until].to_vec()
            })
            .collect();
        let mut at: Vec<Vec<Option<(u32, u32)>>> = lines.iter().map(|l| vec![None; l.len()]).collect();
        for &(h, l) in &g.pairs {
            let w = &set.words[l];
            let k = w.line - from.line;
            at[k][w.word - if k == 0 { first } else { 0 }].get_or_insert((words[h].start_ms, words[h].end_ms));
        }
        out.extend(place(&lines, &at).into_iter().map(|l| (l.start_ms, l.end_ms, lyric_line(&l))));
    }

    // What was heard everywhere else.
    let mut guessed = 0;
    let mut i = 0;
    while i < spoken.len() {
        let (li, wi, start, _) = spoken[i];
        let mut j = i;
        while j < spoken.len() && spoken[j].0 == li && taken[j] == taken[i] {
            j += 1;
        }
        let whole = wi == 0 && j - i == heard.timed[li].words.len();
        let count = words.iter().filter(|w| (i..j).contains(&w.word)).count();
        if !taken[i] && (whole || count >= SCRAP_WORDS) {
            let line = &heard.timed[li];
            let ws = line.words[wi..wi + (j - i)].to_vec();
            let text = ws.iter().map(|w| w.text.as_str()).collect::<String>().trim_end().to_owned();
            guessed += count;
            out.push((start, spoken[j - 1].3, LyricLine { start_ms: start, text, words: ws, guess: line.guess }));
        }
        i = j;
    }
    out.sort_by_key(|l| l.0);

    let from = (0..sets.len()).max_by_key(|&i| (written[i], std::cmp::Reverse(i)))?;
    let mut sung = vec![false; sets[from].words.len()];
    groups.iter().filter(|g| g.set == from).for_each(|g| sung[g.l.0..=g.l.1].fill(true));
    let once = sung.iter().filter(|s| **s).count();
    Some(Fitted {
        lyrics: Lyrics { synced: true, lines: out.iter().map(|l| l.2.text.clone()).collect(), timed: with_breaks(out), credit: None, source: heard.source },
        written: written.iter().sum(),
        guessed,
        unsung: sung.len() - once,
        tail: sung.iter().rev().take_while(|s| !**s).count(),
        again: written[from] - once,
        from,
    })
}

fn lyric_line(l: &Line) -> LyricLine {
    let n = l.words.len();
    let words = l.words.iter().enumerate().map(|(i, w)| LyricWord { start_ms: w.start_ms, text: if i + 1 < n { format!("{} ", w.text) } else { w.text.clone() } }).collect();
    LyricLine { start_ms: l.start_ms, text: l.text(), words, guess: false }
}

/// In order, with an empty line where nobody sings for a while.
fn with_breaks(lines: Vec<(u32, u32, LyricLine)>) -> Vec<LyricLine> {
    use super::transcribe::lines::GAP_MS;
    let mut out: Vec<LyricLine> = Vec::with_capacity(lines.len());
    let mut end = None;
    for (start, stop, line) in lines {
        if let Some(e) = end.filter(|e| start.saturating_sub(*e) >= GAP_MS) {
            out.push(LyricLine { start_ms: e + 500, ..Default::default() });
        }
        end = Some(stop.max(end.unwrap_or(0)));
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plex::details::{LyricsSource, parse_lyrics_text};

    /// Lines heard one after another, a word every 300 ms, 600 ms between lines.
    fn heard(lines: &[&str]) -> Lyrics {
        let mut t = 1_000;
        let mut timed = Vec::new();
        for l in lines {
            let n = l.split(' ').count();
            let words: Vec<LyricWord> = l
                .split(' ')
                .enumerate()
                .map(|(i, w)| LyricWord { start_ms: t + i as u32 * 300, text: if i + 1 < n { format!("{w} ") } else { w.to_owned() } })
                .collect();
            timed.push(LyricLine { start_ms: t, text: (*l).to_owned(), words, guess: false });
            t += n as u32 * 300 + 600;
        }
        Lyrics { synced: true, lines: lines.iter().map(|l| (*l).to_owned()).collect(), timed, credit: None, source: LyricsSource::Auto }
    }

    fn shown(f: &Fitted) -> Vec<&str> {
        f.lyrics.timed.iter().map(|l| l.text.as_str()).filter(|l| !l.is_empty()).collect()
    }

    const RELEASED: &str = "Paint the kitchen yellow in the morning\n\
        Leave the ladder standing by the door\n\
        \n\
        Carry me over the copper river\n\
        Carry me home before the rain\n\
        \n\
        Every penny in the jar is rusted\n\
        Nobody counted what we saved\n\
        \n\
        Carry me over the copper river\n\
        Carry me home before the rain";

    #[test]
    fn a_rewritten_verse_is_kept_as_heard_and_the_rest_reads_as_written() {
        let h = heard(&[
            "paint the chicken yellow in the morning",
            "leave the ladder standing by the door",
            "carry me over the copper liver",
            "carry me home before the rain",
            "somebody parked a tractor on my lawn",
            "i sold it to the neighbour for a dime",
            "carry me over the copper river",
            "carry me hone before the rain",
        ]);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(
            shown(&f),
            [
                "Paint the kitchen yellow in the morning",
                "Leave the ladder standing by the door",
                "Carry me over the copper river",
                "Carry me home before the rain",
                "somebody parked a tractor on my lawn",
                "i sold it to the neighbour for a dime",
                "Carry me over the copper river",
                "Carry me home before the rain",
            ]
        );
        assert_eq!((f.guessed, f.unsung), (16, 12), "the verse only heard, and the written one nobody sings");
        let starts: Vec<u32> = f.lyrics.timed.iter().map(|l| l.start_ms).collect();
        assert_eq!(starts, h.timed.iter().map(|l| l.start_ms).collect::<Vec<_>>(), "timed to this recording");
    }

    #[test]
    fn a_line_sung_more_often_than_written_stays() {
        let h = heard(&[
            "carry me over the copper river",
            "one more for the river tonight",
            "carry me home before the rain",
            "every penny in the jar is rusted",
            "nobody counted what we saved",
        ]);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(shown(&f)[..3], ["Carry me over the copper river", "one more for the river tonight", "Carry me home before the rain"]);
    }

    #[test]
    fn a_verse_nobody_sings_over_its_music_is_left_out() {
        // Four lines' worth of time between two choruses, with nothing sung.
        let mut h = heard(&["carry me over the copper river", "carry me home before the rain", "every penny in the jar is rusted", "nobody counted what we saved"]);
        for l in &mut h.timed[2..] {
            l.start_ms += 12_000;
            l.words.iter_mut().for_each(|w| w.start_ms += 12_000);
        }
        let open = "Carry me over the copper river\nCarry me home before the rain\n\
            Somebody parked a tractor on my lawn\nI sold it to the neighbour for a dime\n\
            Every penny in the jar is rusted\nNobody counted what we saved";
        let f = fit(&h, &[&parse_lyrics_text(open)]).unwrap();
        assert!(!shown(&f).iter().any(|l| l.contains("tractor")), "{:?}", shown(&f));
        assert_eq!(f.unsung, 16);
    }

    #[test]
    fn a_misheard_line_between_right_ones_reads_as_written() {
        let h = heard(&[
            "carry me over the copper river",
            "carry me home before the rain",
            "every pen in the car is trusted",
            "no body count at what we shaved",
            "carry me over the copper river",
            "carry me home before the rain",
        ]);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(shown(&f)[2..4], ["Every penny in the jar is rusted", "Nobody counted what we saved"]);
        assert_eq!(f.guessed, 0);
    }

    #[test]
    fn a_verse_the_hearing_lost_is_filled_in_only_when_there_was_time_for_it() {
        let chorus = ["carry me over the copper river", "carry me home before the rain"];
        let mut h = heard(&[chorus[0], chorus[1], chorus[0], chorus[1]]);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(shown(&f).len(), 4, "no time for a verse: {:?}", shown(&f));
        for l in &mut h.timed[2..] {
            l.start_ms += 6_000;
            l.words.iter_mut().for_each(|w| w.start_ms += 6_000);
        }
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(shown(&f)[2..4], ["Every penny in the jar is rusted", "Nobody counted what we saved"]);
        assert!(f.lyrics.timed.windows(2).all(|p| p[0].start_ms <= p[1].start_ms));
    }

    #[test]
    fn two_versions_each_give_the_verse_they_have() {
        let demo = "Somebody parked a tractor on my lawn\nI sold it to the neighbor for a dime";
        let h = heard(&[
            "paint the kitchen yellow in the morning",
            "leave the ladder standing by the door",
            "somebody parked attractor on my lawn",
            "i sold it to the neighbor for a dine",
        ]);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED), &parse_lyrics_text(demo)]).unwrap();
        assert_eq!(
            shown(&f),
            [
                "Paint the kitchen yellow in the morning",
                "Leave the ladder standing by the door",
                "Somebody parked a tractor on my lawn",
                "I sold it to the neighbor for a dime",
            ]
        );
        assert_eq!(f.guessed, 0);
    }

    #[test]
    fn another_songs_words_are_never_put_in() {
        let h = heard(&["somebody parked a tractor on my lawn", "i sold it to the neighbour for a dime", "in the morning by the door"]);
        assert_eq!(fit(&h, &[&parse_lyrics_text(RELEASED)]), None);
        assert_eq!(fit(&h, &[]), None);
        assert_eq!(fit(&Lyrics::default(), &[&parse_lyrics_text(RELEASED)]), None);
    }

    #[test]
    fn lines_the_model_wasnt_sure_of_stay_marked() {
        let mut h = heard(&["carry me over the copper river", "carry me home before the rain", "somebody parked a tractor on my lawn"]);
        h.timed.iter_mut().for_each(|l| l.guess = true);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(f.lyrics.timed.iter().map(|l| l.guess).collect::<Vec<_>>(), [false, false, true], "written lines aren't guesses");
    }

    #[test]
    fn a_long_rest_keeps_its_empty_line() {
        let mut h = heard(&["carry me over the copper river", "carry me home before the rain"]);
        h.timed[1].start_ms += 20_000;
        h.timed[1].words.iter_mut().for_each(|w| w.start_ms += 20_000);
        let f = fit(&h, &[&parse_lyrics_text(RELEASED)]).unwrap();
        assert_eq!(f.lyrics.timed.iter().map(|l| l.text.is_empty()).collect::<Vec<_>>(), [false, true, false]);
    }

    #[test]
    fn a_word_that_counts_as_several_is_no_trouble() {
        let song = "na-na-na-na-na na-na-na-na-na\nna na na na na na na na na na\nCarry me home before the rain";
        for said in ["na-na-na-na-na-na-na-na-na-na-na-na", "na na-na-na-na-na-na-na-na na na"] {
            let f = fit(&heard(&[said, "Carry me home before the rain"]), &[&parse_lyrics_text(song)]).unwrap();
            assert_eq!(shown(&f).last(), Some(&"Carry me home before the rain"));
        }
    }
}
