//! Where to cut a song so the speech model hears it in pieces.
//!
//! The model listens to 30 seconds at a time. Left to cut a song itself it
//! often starts in the middle of a word, and a bad start can cost it every
//! word of those 30 seconds: whole verses went missing. Cut where the song
//! is quietest, each piece starts with a line.

use super::audio::RATE;
use super::lines::{self, Segment};
use super::quiet;

/// Loudness is measured over frames this long.
const FRAME_MS: usize = 100;
/// The shortest and longest piece (ms). A piece fits the model's 30 s with
/// room to spare.
const SHORTEST_MS: usize = 18_000;
const LONGEST_MS: usize = 28_000;
/// The song's last piece is no shorter than this.
const LAST_MS: usize = 5_000;
/// A song this long that gives fewer lines than [`FEW_LINES`] gives few
/// words.
const FEW_WORDS_SECONDS: usize = 60;
const FEW_LINES: usize = 5;

/// The pieces of 16 kHz mono audio, as (start, end) in ms: end to end, from
/// the start to the end of the song.
pub fn cut(pcm: &[f32]) -> Vec<(u32, u32)> {
    let frame = RATE as usize * FRAME_MS / 1000;
    let loud: Vec<f32> = pcm.chunks(frame).map(|f| f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).collect();
    let len = (pcm.len() * 1000 / RATE as usize) as u32;
    let (shortest, longest, last) = (SHORTEST_MS / FRAME_MS, LONGEST_MS / FRAME_MS, LAST_MS / FRAME_MS);
    // Half a second around a frame.
    let around = |i: usize| loud[i.saturating_sub(2)..(i + 3).min(loud.len())].iter().sum::<f32>();
    let mut out = Vec::new();
    let mut from = 0;
    while loud.len() - from > longest {
        let to = (from + longest).min(loud.len() - last);
        let at = (from + shortest..to).min_by(|a, b| around(*a).total_cmp(&around(*b))).unwrap_or(to);
        out.push(((from * FRAME_MS) as u32, (at * FRAME_MS) as u32));
        from = at;
    }
    if len > (from * FRAME_MS) as u32 {
        out.push(((from * FRAME_MS) as u32, len));
    }
    out
}

/// The samples of a piece.
pub fn slice(pcm: &[f32], (a, b): (u32, u32)) -> &[f32] {
    let at = |ms: u32| (ms as usize * RATE as usize / 1000).min(pcm.len());
    &pcm[at(a)..at(b).max(at(a))]
}

/// How much a hearing of a piece is worth: how sure the model was of its
/// words, and a little for how many it found (a verse lost altogether can
/// leave a few words it's sure of). Measured on real songs: this picks the
/// better of two hearings nearly every time.
fn worth(segments: &[Segment]) -> f32 {
    let words = segments.iter().map(|s| s.words.len()).sum::<usize>() as f32;
    let sure = segments.iter().map(|s| s.sure.unwrap_or(1.0) * s.words.len() as f32).sum::<f32>() / words.max(1.0);
    sure.powi(3) * words.sqrt()
}

/// Each piece's segments. A segment goes by its middle: a piece's first word
/// is often timed a moment before the cut, which would put its line in the
/// piece before.
pub fn split(pieces: &[(u32, u32)], segments: Vec<Segment>) -> Vec<Vec<Segment>> {
    let mut out: Vec<Vec<Segment>> = vec![Vec::new(); pieces.len()];
    for s in segments {
        let at = s.words.first().zip(s.words.last()).map_or(0, |(a, b)| a.start_ms.midpoint(b.end_ms));
        let i = pieces.partition_point(|p| p.0 <= at).max(1) - 1;
        if let Some(p) = out.get_mut(i) {
            p.push(s);
        }
    }
    out
}

/// One song heard twice over the same pieces (its voice and its whole mix):
/// for each piece, the better hearing.
pub fn better(pieces: &[(u32, u32)], a: Vec<Segment>, b: Vec<Segment>) -> Vec<Segment> {
    split(pieces, a).into_iter().zip(split(pieces, b)).flat_map(|(a, b)| if worth(&b) > worth(&a) { b } else { a }).collect()
}

/// The song's lines from its voice (`pcm`, its quiet parts hushed) and its
/// whole mix, heard over the same pieces. Lines found where the voice was
/// quiet are made up and left out, and so are unsure ones.
pub fn both(pieces: &[(u32, u32)], pcm: &[f32], voice: Vec<Segment>, mix: Vec<Segment>, prompt: &str) -> Vec<Segment> {
    let quiet = quiet::spans(pcm);
    let voice = quiet::drop_made_up(voice, &quiet);
    // The mix only counts as what would be shown of it.
    let found = |s: &[Segment]| lines::to_lines(s).len();
    let whole = lines::keep_sure(mix.clone(), prompt);
    // Few words from the voice: separating it or hushing it may have lost
    // the singing, so the mix alone counts when it has more.
    let (lines, seconds) = (found(&lines::sure_ones(voice.clone(), prompt)), pcm.len() / RATE as usize);
    if seconds >= FEW_WORDS_SECONDS && lines < FEW_LINES && found(&whole) > lines {
        tracing::info!(lines, seconds, "few words from the voice alone: the whole mix's are used");
        return whole;
    }
    let kept = lines::keep_sure(better(pieces, voice.clone(), quiet::drop_made_up(mix, &quiet)), prompt);
    // Made-up lines from the mix, where the voice has none, can make the
    // whole song sound made up: the voice's own lines still count.
    if kept.is_empty() { lines::keep_sure(voice, prompt) } else { kept }
}

#[cfg(test)]
mod tests {
    use super::super::lines::Word;
    use super::*;

    fn seg(at: u32, text: &str, sure: f32) -> Segment {
        Segment { words: text.split(' ').map(|w| Word { start_ms: at, end_ms: at + 100, text: format!(" {w}") }).collect(), sure: Some(sure) }
    }

    #[test]
    fn each_piece_keeps_the_better_hearing() {
        let pieces = [(0, 20_000), (20_000, 40_000), (40_000, 60_000)];
        let voice = vec![seg(1_000, "one two", 0.9), seg(21_000, "la la la", 0.4), seg(30_000, "la", 0.5)];
        let mix = vec![seg(1_000, "won too", 0.7), seg(20_000, "three four", 0.8), seg(45_000, "five", 0.6)];
        let said: Vec<String> = better(&pieces, voice, mix).iter().map(|s| s.words.iter().map(|w| w.text.as_str()).collect()).collect();
        assert_eq!(said, [" one two", " three four", " five"]);
        // Two words it's sure of don't beat a verse.
        let lost = vec![seg(1_000, "peace out", 0.95)];
        let verse = vec![seg(1_000, "a whole verse with a lot more words in it", 0.85)];
        assert_eq!(better(&pieces, lost, verse.clone()), verse);
    }

    #[test]
    fn a_few_words_from_the_voice_beat_a_mix_that_sounds_made_up() {
        let pcm: Vec<f32> = (0..70 * RATE as usize).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let pieces = cut(&pcm);
        let line = |at: u32, text: &str, sure| {
            let words = text.split(' ').enumerate().map(|(i, w)| Word { start_ms: at + i as u32 * 400, end_ms: at + i as u32 * 400 + 300, text: format!(" {w}") });
            Segment { words: words.collect(), sure: Some(sure) }
        };
        let voice = vec![line(1_000, "hold on to me", 0.9), line(30_000, "hold on tonight", 0.9)];
        let mix = |sure| (0..10).map(|i| line(i * 6_000, "words nobody ever sang", sure)).collect::<Vec<_>>();
        let got = both(&pieces, &pcm, voice.clone(), mix(0.5), "");
        assert!(voice.iter().all(|v| got.contains(v)), "{got:?}");
        assert_eq!(both(&pieces, &pcm, voice.clone(), mix(0.85), "").len(), 10, "a clear mix with more lines wins");
        // More of the mix around it than of the voice: the voice still counts.
        let far = [(0, 10_000), (10_000, 29_000), (29_000, 40_000), (40_000, 70_000)];
        let voice = vec![line(1_000, "hold on to me and never let me go", 0.95), line(30_000, "hold on tonight till the morning comes around", 0.95)];
        let got = both(&far, &pcm, voice.clone(), (0..40).map(|i| line(11_000 + i * 1_400, "words nobody ever sang", 0.5)).collect(), "");
        assert_eq!(got, voice);
    }

    #[test]
    fn a_line_timed_just_before_its_cut_stays_with_its_piece() {
        let pieces = [(0, 20_000), (20_000, 40_000)];
        let line = |at: u32, text: &str, sure| {
            let words = text.split(' ').enumerate().map(|(i, w)| Word { start_ms: at + i as u32 * 400, end_ms: at + i as u32 * 400 + 300, text: format!(" {w}") });
            Segment { words: words.collect(), sure: Some(sure) }
        };
        let voice = vec![line(1_000, "one two three", 0.9), line(19_900, "four five six", 0.6)];
        let mix = vec![line(1_000, "won too tree", 0.6), line(20_100, "for five sticks", 0.8)];
        let said: Vec<String> = better(&pieces, voice, mix).iter().map(|s| s.words.iter().map(|w| w.text.as_str()).collect()).collect();
        assert_eq!(said, [" one two three", " for five sticks"]);
    }

    /// Singing with a rest (0.6 s) at each of `rests` (seconds).
    fn song(seconds: usize, rests: &[f32]) -> Vec<f32> {
        let mut pcm: Vec<f32> = (0..seconds * RATE as usize).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        for r in rests {
            let a = (r * RATE as f32) as usize;
            pcm[a..a + RATE as usize * 6 / 10].fill(0.0);
        }
        pcm
    }

    #[test]
    fn a_song_is_cut_where_it_rests() {
        let p = cut(&song(70, &[5.0, 22.0, 45.0]));
        assert_eq!(p.len(), 3, "{p:?}");
        assert!((22_000..=22_600).contains(&p[0].1) && (45_000..=45_600).contains(&p[1].1), "{p:?}");
    }

    #[test]
    fn pieces_cover_the_whole_song_and_fit_the_model() {
        for seconds in [1, 27, 28, 29, 33, 47, 61, 200] {
            let pcm = song(seconds, &[]);
            let p = cut(&pcm);
            assert_eq!((p[0].0, p.last().unwrap().1), (0, seconds as u32 * 1000), "{seconds}");
            assert!(p.windows(2).all(|w| w[0].1 == w[1].0), "{p:?}");
            assert!(p.iter().all(|(a, b)| b > a && b - a <= LONGEST_MS as u32), "{p:?}");
            assert_eq!(p.iter().map(|x| slice(&pcm, *x).len()).sum::<usize>(), pcm.len());
        }
        assert!(cut(&[]).is_empty());
    }
}
