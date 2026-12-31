//! Local search.
//!
//! - FTS5 over artists, albums (+ album artist), tracks (+ album artist,
//!   album, track artist) and playlists; tokenizer `unicode61
//!   remove_diacritics 2`, so "beyonce" finds "Beyoncé".
//! - Words are read by [`searchtext`]: spelling variants and shorthand
//!   ("thru" / "through", "pt 2" / "part II"), apostrophes, hyphens and "$"
//!   fold the same way on both sides. Each query word becomes a group of
//!   its spellings; every group must match, in any order, as a prefix.
//! - The library's word list (from the FTS vocab tables, kept in memory)
//!   adds the forms the index splits differently: "kayq" also finds
//!   "Kay-Q", "kay q" also finds "Kayq".
//! - "and" and small words like "the" between other words are not
//!   required (names write them many ways or leave them out).
//! - Fallbacks, ranked below everything found before them:
//!   1. typos, when the words as typed find fewer than [`FUZZY_BELOW`]
//!      results and a word is nowhere in the library (or nothing was
//!      found): each word of 5+ letters also matches library words one
//!      edit away (wrong, missing, extra or swapped letter);
//!   2. when nothing matches every word: words the library has nowhere
//!      are left out, else one word at a time.
//! - Typo corrections are silent: the corrected query comes back in
//!   `corrected` for the search box to offer as a suggestion.
//! - User input never reaches FTS syntax: it is folded into word tokens and
//!   each one is double-quoted, so quotes, `*`, `-`, `NEAR`, `AND`/`OR`/
//!   `NOT`, column filters and parentheses are inert.
//! - Ranking: tier first (exact title, then title or title part prefix,
//!   phrase, every word in the title, words in other fields, typo, missing
//!   word), a title and its artist both named ("low tide mara venn") just
//!   under an exact title, then boosts for plays, rating and recency, the query's own
//!   spelling over a variant ("tonite" puts "Tonite" above "Tonight"), a
//!   small kind bias for the top result (artist, album, track, playlist)
//!   and shorter titles first. The tiers where every word is in
//!   the title sit close together, so a much played song can pass a never
//!   played exact title; the others stay 100 apart, which plays never
//!   cross.
//! - Guests a title credits ("Song (feat. X)") are names, not words of the
//!   title, so searching for X lists X's own songs before the ones X is on.
//! - An artist's name lists their songs most played first, then best known.

use std::cmp::Ordering;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{Connection, params};

use crate::error::AppResult;
use crate::model::{Album, Artist, Playlist, Track};

use super::DbHandle;
use super::popular;
use super::queries::now_s;
use super::searchtext::{self, canon, canonical, canonical_of, edits_within, forms_of, max_typos, words};
use super::store::{ALBUM_COLS, ARTIST_COLS, PLAYLIST_COLS, TRACK_COLS, row_album, row_artist, row_playlist, row_track};
use super::source::RemoteHits;
use super::types::*;

pub use searchtext::normalize;

const MAX_QUERY_CHARS: usize = 200;
const MAX_TOKENS: usize = 8;
const MAX_TOKEN_CHARS: usize = 40;
/// The typo pass runs when the words as typed find fewer results than this.
pub const FUZZY_BELOW: usize = 5;
const MAX_FUZZY_ALTS: usize = 4;
const MAX_SPLITS: usize = 3;
const TRACK_CANDIDATES: i64 = 300;
/// Distinct artist lines split into credited names per search.
const CREDITED_LINES: i64 = 40;
const OTHER_CANDIDATES: i64 = 120;
const ALL_SONGS: usize = 4;
const ALL_SHELF: usize = 10;
const FILTER_DEFAULT: usize = 50;
const VOCAB_RELOAD_MIN: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- text

/// Word tokens the way FTS5 unicode61 splits them (alphanumerics).
pub fn tokens(normalized: &str) -> Vec<String> {
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// True when `a` and `b` are within one edit (optimal string alignment:
/// insert, delete, substitute or swap two adjacent chars).
pub fn within_one_edit(a: &[char], b: &[char]) -> bool {
    let (la, lb) = (a.len(), b.len());
    if la.abs_diff(lb) > 1 {
        return false;
    }
    let p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    if p == la && p == lb {
        return true;
    }
    let (ra, rb) = (&a[p..], &b[p..]);
    match la.cmp(&lb) {
        Ordering::Equal => {
            ra[1..] == rb[1..] || (ra.len() >= 2 && ra[0] == rb[1] && ra[1] == rb[0] && ra[2..] == rb[2..])
        }
        Ordering::Greater => ra[1..] == *rb,
        Ordering::Less => *ra == rb[1..],
    }
}

// ---------------------------------------------------------------- vocab

/// Every word in the index, with how many items use it.
struct Vocab {
    generation: u64,
    loaded_at: Instant,
    /// Sorted, deduped terms (already folded by the tokenizer).
    sorted: Vec<String>,
    /// Items per term, parallel to `sorted`.
    docs: Vec<u32>,
    /// Each term reversed with its index in `sorted`, sorted: finds terms by
    /// how they end.
    reversed: Vec<(String, u32)>,
}

impl Vocab {
    fn load(c: &Connection, generation: u64) -> AppResult<Self> {
        let mut all: Vec<(String, u32)> = Vec::new();
        for t in ["artists_vocab", "albums_vocab", "tracks_vocab", "playlists_vocab"] {
            let mut st = c.prepare(&format!("SELECT term, doc FROM {t}"))?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?;
            for r in rows {
                all.push(r?);
            }
        }
        all.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut sorted: Vec<String> = Vec::with_capacity(all.len());
        let mut docs: Vec<u32> = Vec::with_capacity(all.len());
        for (t, d) in all {
            if sorted.last() == Some(&t) {
                let last = docs.last_mut().expect("parallel");
                *last = last.saturating_add(d);
            } else {
                sorted.push(t);
                docs.push(d);
            }
        }
        let mut reversed: Vec<(String, u32)> =
            sorted.iter().enumerate().map(|(i, t)| (t.chars().rev().collect(), i as u32)).collect();
        reversed.sort_unstable();
        Ok(Self { generation, loaded_at: Instant::now(), sorted, docs, reversed })
    }

    fn contains(&self, term: &str) -> bool {
        self.sorted.binary_search_by(|t| t.as_str().cmp(term)).is_ok()
    }

    fn has_prefix(&self, token: &str) -> bool {
        let i = self.sorted.partition_point(|t| t.as_str() < token);
        self.sorted.get(i).is_some_and(|t| t.starts_with(token))
    }

    /// Two library words that run together into `text` ("kayq" → "kay q";
    /// a "$" read as "s": "risky" → "ri ky"), as FTS phrases.
    fn splits(&self, text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        if chars.len() < 4 {
            return out;
        }
        for i in 1..chars.len() {
            let left: String = chars[..i].iter().collect();
            if !self.contains(&left) {
                continue;
            }
            let right: String = chars[i..].iter().collect();
            if self.contains(&right) {
                out.push(format!("{left} {right}"));
            }
            if chars[i] == 's' && i + 1 < chars.len() {
                let right: String = chars[i + 1..].iter().collect();
                if self.contains(&right) {
                    out.push(format!("{left} {right}"));
                }
            }
            if out.len() >= MAX_SPLITS {
                break;
            }
        }
        out
    }

    /// Library words one edit from `token` (wrong, missing, extra or
    /// swapped letter), most used first. A word one edit away keeps either
    /// the token's first half or its last half as typed, so the candidates
    /// are the terms starting with the one or ending with the other: two
    /// binary searches, not a pass over every word.
    fn fuzzy(&self, token: &str) -> Vec<String> {
        let q: Vec<char> = token.chars().collect();
        let l = q.len();
        if max_typos(l) == 0 {
            return Vec::new();
        }
        let a = (l - 1) / 2;
        let head: String = q[..a].iter().collect();
        let tail: String = q[a + 1..].iter().rev().collect();
        let mut cands: Vec<u32> = Vec::new();
        let from = self.sorted.partition_point(|t| t.as_str() < head.as_str());
        cands.extend(
            self.sorted[from..].iter().take_while(|t| t.starts_with(head.as_str())).enumerate().map(|(k, _)| (from + k) as u32),
        );
        let from = self.reversed.partition_point(|(t, _)| t.as_str() < tail.as_str());
        cands.extend(self.reversed[from..].iter().take_while(|(t, _)| t.starts_with(tail.as_str())).map(|(_, i)| *i));
        cands.sort_unstable();
        cands.dedup();
        let mut found: Vec<(u32, u32)> = Vec::new();
        for i in cands {
            let term = &self.sorted[i as usize];
            let n = term.chars().count();
            if n + 1 < l || n > l + 1 || term == token {
                continue;
            }
            let c: Vec<char> = term.chars().collect();
            if within_one_edit(&q, &c) {
                found.push((self.docs[i as usize], i));
            }
        }
        found.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)));
        found.truncate(MAX_FUZZY_ALTS);
        found.into_iter().map(|(_, i)| self.sorted[i as usize].clone()).collect()
    }
}

#[derive(Default)]
pub(crate) struct VocabCache {
    inner: Mutex<Option<std::sync::Arc<Vocab>>>,
}

impl VocabCache {
    fn get(&self, c: &Connection, generation: u64) -> AppResult<std::sync::Arc<Vocab>> {
        let mut g = self.inner.lock();
        if let Some(v) = g.as_ref() {
            let fresh = v.generation == generation || v.loaded_at.elapsed() < VOCAB_RELOAD_MIN;
            if fresh {
                return Ok(v.clone());
            }
        }
        let v = std::sync::Arc::new(Vocab::load(c, generation)?);
        *g = Some(v.clone());
        Ok(v)
    }

    /// Reload unconditionally (after a sync finished).
    fn force(&self, c: &Connection, generation: u64) -> AppResult<()> {
        let v = std::sync::Arc::new(Vocab::load(c, generation)?);
        *self.inner.lock() = Some(v);
        Ok(())
    }
}

// ---------------------------------------------------------------- query

/// One query word.
#[derive(Debug, Clone, PartialEq)]
pub struct QToken {
    /// Folded and joined ("don't" → "dont").
    pub text: String,
    /// The parts the index stores for it ("don", "t").
    pub pieces: Vec<String>,
    /// "and" (or "&", "+") or a small word like "the" between other words:
    /// names write them many ways or leave them out, so they are not
    /// required.
    pub optional: bool,
}

/// A parsed, sanitized query.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedQuery {
    /// Canonical query text (canonical words joined by single spaces).
    pub norm: String,
    /// The folded words as typed.
    pub tokens: Vec<String>,
    pub toks: Vec<QToken>,
    /// FTS5 MATCH expression for the words as typed and their spellings;
    /// None when there is nothing to search for.
    pub fts: Option<String>,
    /// A lone 1–2 char token (first keystrokes). Matching every word with
    /// that prefix and bm25-ranking tens of thousands of rows is too slow
    /// and not useful, so short queries match titles that *start* with the
    /// token (`title : ^"r"*`) and take the most played candidates.
    pub short: bool,
}

const SHORT_MAX_CHARS: usize = 2;

fn quote(t: &str) -> String {
    format!("\"{}\"", t.replace('"', "\"\""))
}

/// Parse user input into words and a safe FTS5 expression.
pub fn parse_query(raw: &str) -> ParsedQuery {
    let clipped: String = raw.chars().take(MAX_QUERY_CHARS).collect();
    let mut toks: Vec<QToken> = words(&clipped)
        .into_iter()
        .take(MAX_TOKENS)
        .map(|w| QToken {
            text: w.text.chars().take(MAX_TOKEN_CHARS).collect(),
            pieces: w.pieces.into_iter().map(|p| p.chars().take(MAX_TOKEN_CHARS).collect()).collect(),
            optional: false,
        })
        .collect();
    let n = toks.len();
    for (i, t) in toks.iter_mut().enumerate() {
        // "and" typed as a word may be the start of "android" while it is
        // the last word; a symbol never is.
        let small = canon(&t.text) == "and" || searchtext::STOPWORDS.contains(&t.text.as_str());
        t.optional = small && (t.pieces.is_empty() || i + 1 < n);
    }
    let tokens: Vec<String> = toks.iter().map(|t| t.text.clone()).collect();
    let norm = tokens.iter().map(|t| canon(t)).collect::<Vec<_>>().join(" ");
    if toks.is_empty() {
        return ParsedQuery { norm, tokens, toks, fts: None, short: false };
    }
    if toks.len() == 1 && toks[0].text.chars().count() <= SHORT_MAX_CHARS && !toks[0].pieces.is_empty() {
        let fts = format!("title : ^{}*", quote(&toks[0].pieces.join(" ")));
        return ParsedQuery { norm, tokens, toks, fts: Some(fts), short: true };
    }
    let mut q = ParsedQuery { norm, tokens, toks, fts: None, short: false };
    q.fts = build_fts(&q, &Extra::default());
    q
}

/// What the library's word list adds to a query.
#[derive(Debug, Clone, Default)]
pub struct Extra {
    /// More spellings per word (FTS phrases, matched whole).
    pub alts: Vec<Vec<String>>,
    /// `joins[i]`: words i and i+1 also match run together as one word.
    pub joins: Vec<bool>,
    /// Words left out (the missing-word fallback).
    pub skip: Vec<usize>,
    /// Short words also matched letter by letter ("rem" finds "R.E.M."),
    /// kept apart from `alts` so they don't count as library words.
    pub spelled: Vec<Option<String>>,
    /// Words match whole, not as the start of a longer word, except the
    /// last word, which may still be the start of a title's word (it may be
    /// half typed). The missing-word fallback: with a word left out, "wrld"
    /// finding "WRLDFMS" in a credit is a guess on a guess.
    pub whole: bool,
}

/// How a word's typed form matches.
#[derive(Clone, Copy, PartialEq)]
enum Match {
    /// The start of any word.
    Prefix,
    /// A whole word.
    Whole,
    /// A whole word, or the start of a word in the title.
    WholeOrTitle,
    /// A whole word, or the start of the title.
    WholeOrTitleStart,
}

/// One word's FTS group: as typed (as `m` says), its parts as a phrase,
/// its spellings and any extra forms.
fn group_expr(t: &QToken, extra: &[String], m: Match) -> String {
    let typed = |p: &str| match m {
        Match::Prefix => vec![format!("{}*", quote(p))],
        Match::Whole => vec![quote(p)],
        Match::WholeOrTitle => vec![quote(p), format!("title : {}*", quote(p))],
        Match::WholeOrTitleStart => vec![quote(p), format!("title : ^{}*", quote(p))],
    };
    let mut parts = typed(&t.text);
    if !t.pieces.is_empty() && t.pieces != [t.text.clone()] {
        parts.extend(typed(&t.pieces.join(" ")));
    }
    parts.extend(searchtext::variants(&t.text).map(quote));
    parts.extend(extra.iter().map(|e| quote(e)));
    let mut seen = std::collections::HashSet::new();
    parts.retain(|p| seen.insert(p.clone()));
    if parts.len() == 1 { parts.remove(0) } else { format!("({})", parts.join(" OR ")) }
}

/// The FTS5 expression for a parsed query plus extra forms.
pub fn build_fts(q: &ParsedQuery, extra: &Extra) -> Option<String> {
    let n = q.toks.len();
    let kept = |i: &usize| !extra.skip.contains(i);
    let mut idx: Vec<usize> = (0..n).filter(kept).filter(|i| !q.toks[*i].optional).collect();
    if idx.is_empty() {
        idx = (0..n).filter(kept).filter(|i| !q.toks[*i].pieces.is_empty()).collect();
    }
    if idx.is_empty() {
        return None;
    }
    let none: Vec<String> = Vec::new();
    let g = |i: usize| {
        let mut forms = extra.alts.get(i).unwrap_or(&none).clone();
        forms.extend(extra.spelled.get(i).cloned().flatten());
        // Left on its own, a half typed word only starts a title: "wrld"
        // alone is no reason to list every title with "WRLDFMS" in it.
        let m = match (extra.whole, i + 1 == n) {
            (false, _) => Match::Prefix,
            (true, false) => Match::Whole,
            (true, true) if idx.len() == 1 => Match::WholeOrTitleStart,
            (true, true) => Match::WholeOrTitle,
        };
        group_expr(&q.toks[i], &forms, m)
    };
    let mut parts = Vec::new();
    let mut k = 0;
    while k < idx.len() {
        let i = idx[k];
        if k + 1 < idx.len() && idx[k + 1] == i + 1 && extra.joins.get(i) == Some(&true) {
            let joined = format!("{}{}", q.toks[i].text, q.toks[i + 1].text);
            let star = if extra.whole && i + 2 < n { "" } else { "*" };
            parts.push(format!("(({} AND {}) OR {}{star})", g(i), g(i + 1), quote(&joined)));
            k += 2;
        } else {
            parts.push(g(i));
            k += 1;
        }
    }
    // Explicit AND: FTS5 only joins bare phrases implicitly.
    Some(parts.join(" AND "))
}

/// Every word but one, for each word that can be left out.
fn drop_one_fts(q: &ParsedQuery, extra: &Extra) -> Option<String> {
    let required: Vec<usize> = (0..q.toks.len()).filter(|i| !q.toks[*i].optional).collect();
    if required.len() < 2 {
        return None;
    }
    let ors: Vec<String> = required
        .iter()
        .filter_map(|&i| build_fts(q, &Extra { skip: vec![i], ..extra.clone() }))
        .map(|e| format!("({e})"))
        .collect();
    Some(ors.join(" OR "))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Found with a word left out.
    Partial = 0,
    /// Found through a typo.
    Fuzzy = 1,
    /// Every word starts a word somewhere in the name or its fields.
    WordPrefix = 2,
    /// The words in a row inside the title.
    Phrase = 3,
    /// The title, or one part of a title like "A / B", starts with the query.
    TitlePrefix = 4,
    /// The whole title and who it's by (or the album it's on): "low tide
    /// mara venn".
    Named = 5,
    Exact = 6,
}

/// Separators that split a title into parts ("Side A / Side B", "Song -
/// Live", "One + Two").
const PART_SEPARATORS: &[&str] = &[" / ", "/", " - ", " – ", " — ", " + ", " | ", "; "];

fn title_parts(title: &str) -> Vec<String> {
    let mut parts = vec![title.to_string()];
    for sep in PART_SEPARATORS {
        parts = parts.iter().flat_map(|p| p.split(sep).map(str::to_string).collect::<Vec<_>>()).collect();
    }
    parts.retain(|p| !p.trim().is_empty());
    parts
}

/// True when the query's canonical words appear in a row in `words`, the
/// last one as a prefix.
fn has_phrase(words: &[&str], q: &[&str]) -> bool {
    let n = q.len();
    if n == 0 || words.len() < n {
        return false;
    }
    words.windows(n).any(|w| w[..n - 1] == q[..n - 1] && w[n - 1].starts_with(q[n - 1]))
}

/// How each query word matched one item.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Hit {
    Missing,
    Typo,
    Word,
}

fn word_hits(q: &ParsedQuery, forms: &[String], typos: bool) -> Vec<Hit> {
    let n = q.toks.len();
    let mut hits = vec![Hit::Missing; n];
    for (i, t) in q.toks.iter().enumerate() {
        if t.optional {
            hits[i] = Hit::Word;
            continue;
        }
        let c = canon(&t.text);
        if forms.iter().any(|f| f.starts_with(c) || f.starts_with(t.text.as_str())) {
            hits[i] = Hit::Word;
        }
    }
    // "kay q" against "Kayq": two words run together.
    for i in 0..n.saturating_sub(1) {
        if hits[i] == Hit::Word && hits[i + 1] == Hit::Word {
            continue;
        }
        let joined = format!("{}{}", q.toks[i].text, q.toks[i + 1].text);
        if forms.iter().any(|f| f.starts_with(&joined)) {
            hits[i] = Hit::Word;
            hits[i + 1] = Hit::Word;
        }
    }
    if typos {
        for (i, t) in q.toks.iter().enumerate() {
            if hits[i] != Hit::Missing {
                continue;
            }
            let qc: Vec<char> = t.text.chars().collect();
            let max = max_typos(qc.len());
            if max > 0 && forms.iter().any(|f| edits_within(&qc, &f.chars().collect::<Vec<_>>(), max).is_some()) {
                hits[i] = Hit::Typo;
            }
        }
    }
    hits
}

/// Match tier of a result given its title and other searchable fields, and
/// whether the title alone holds the match.
pub fn tier(q: &ParsedQuery, title: &str, others: &[Option<&str>]) -> (Tier, bool) {
    let (t, in_title, _) = rate(q, title, others);
    (t, in_title)
}

/// True when a title may have parts ("A / B", "A - Live").
fn may_have_parts(title: &str) -> bool {
    title.contains(['/', '-', '\u{2013}', '\u{2014}', '+', '|', ';'])
}

/// True when the query says the whole title and, with its other words, one
/// other field (the artist, a guest or the album): "low tide mara venn",
/// "mara low tide". Words may come in any order; the last may be cut short.
fn named(q: &ParsedQuery, tw: &[searchtext::Word], others: &[Vec<searchtext::Word>]) -> bool {
    let small = |w: &str| canon(w) == "and" || searchtext::STOPWORDS.contains(&w);
    let mut title: Vec<&str> = tw.iter().map(|w| canon(&w.text)).collect();
    // Small words may be left out of the typed title, unless it's all small.
    if title.iter().any(|w| !small(w)) {
        title.retain(|w| !small(w));
    }
    if title.is_empty() || q.toks.len() < 2 {
        return false;
    }
    let mut left: Vec<&QToken> = Vec::new();
    for t in &q.toks {
        match title.iter().position(|w| *w == canon(&t.text)) {
            Some(i) => {
                title.remove(i);
            }
            None if small(&t.text) => {}
            None => left.push(t),
        }
    }
    let last = q.toks.last().map(|t| t.text.as_str()).unwrap_or_default();
    title.is_empty()
        && !left.is_empty()
        && others.iter().any(|o| {
            let forms = forms_of(o);
            left.iter().all(|t| {
                let c = canon(&t.text);
                forms.iter().any(|f| f == c || *f == t.text || (t.text == last && f.starts_with(last)))
            })
        })
}

fn judge(q: &ParsedQuery, title: &str, tw: &[searchtext::Word], others: &[Vec<searchtext::Word>]) -> (Tier, bool) {
    let t = canonical_of(tw);
    if t == q.norm {
        return (Tier::Exact, true);
    }
    // "rem" and "R.E.M.": the same name once single letters run together.
    if t.contains(' ') || q.norm.contains(' ') {
        let (tj, qj) = (searchtext::join_letters(&t), searchtext::join_letters(&q.norm));
        if !qj.is_empty() && (tj != t || qj != q.norm) && tj == qj {
            return (Tier::Exact, true);
        }
    }
    if !q.norm.is_empty() && t.starts_with(&q.norm) {
        return (Tier::TitlePrefix, true);
    }
    if may_have_parts(title) {
        let parts = title_parts(title);
        if parts.len() > 1 && parts.iter().any(|p| canonical(p).starts_with(&q.norm)) {
            return (Tier::TitlePrefix, true);
        }
    }
    let t_words: Vec<&str> = t.split(' ').collect();
    let q_words: Vec<&str> = q.norm.split(' ').collect();
    if q_words.len() > 1 && has_phrase(&t_words, &q_words) {
        return (Tier::Phrase, true);
    }
    let title_forms = forms_of(tw);
    if named(q, tw, others) {
        return (Tier::Named, true);
    }
    if word_hits(q, &title_forms, false).iter().all(|h| *h == Hit::Word) {
        return (Tier::WordPrefix, true);
    }
    let mut all_forms = title_forms.clone();
    for o in others {
        all_forms.extend(forms_of(o));
    }
    let hits = word_hits(q, &all_forms, true);
    let tier = match hits.iter().copied().min().unwrap_or(Hit::Word) {
        Hit::Word => return (Tier::WordPrefix, false),
        Hit::Typo => Tier::Fuzzy,
        Hit::Missing => Tier::Partial,
    };
    let title_holds = word_hits(q, &title_forms, true).iter().all(|h| *h != Hit::Missing);
    (tier, title_holds)
}

/// Score of each tier, before boosts. Where every word is in the title the
/// tiers sit close, so plays can carry a song past a never played exact
/// title; elsewhere they stay 100 apart and boosts (under 60) never cross.
fn tier_base(tier: Tier, in_title: bool) -> f64 {
    let title = if in_title { 5.0 } else { 0.0 };
    match tier {
        Tier::Exact => 355.0,
        Tier::Named => 340.0,
        Tier::TitlePrefix => 330.0,
        Tier::Phrase => 320.0,
        Tier::WordPrefix if in_title => 310.0,
        Tier::WordPrefix => 200.0,
        Tier::Fuzzy => 100.0 + title,
        Tier::Partial => title,
    }
}

/// Final score: the tier's base plus boosts for plays, recency and short
/// titles.
pub fn score(tier: Tier, in_title: bool, plays: u32, last_viewed: Option<i64>, title_len: usize, now: i64) -> f64 {
    let plays_boost = (6.0 * (1.0 + plays as f64).ln()).min(25.0);
    let recency = match last_viewed {
        Some(t) => {
            let days = ((now - t).max(0) as f64) / 86_400.0;
            if days <= 7.0 { 10.0 } else { (10.0 * (1.0 - (days - 7.0) / 83.0)).max(0.0) }
        }
        None => 0.0,
    };
    let len_penalty = (title_len as f64 / 20.0).min(4.0);
    tier_base(tier, in_title) + plays_boost + recency - len_penalty
}

/// Boost for a name holding every query word as typed, not only a variant
/// of it: "tonite" ranks "Tonite" above "Tonight".
const SPELLED_BONUS: f64 = 15.0;

/// Up to 5 for a rated song (Plex ratings run 0 to 10).
fn rating_boost(r: Option<f32>) -> f64 {
    f64::from(r.unwrap_or(0.0).clamp(0.0, 10.0)) / 2.0
}

/// Tier, whether the title holds the match, and the spelling bonus. Each
/// name is split into words once.
fn rate(q: &ParsedQuery, title: &str, others: &[Option<&str>]) -> (Tier, bool, f64) {
    let (base, credit) = searchtext::split_credit(title);
    let tw = words(&base);
    let mut ow: Vec<Vec<searchtext::Word>> = others.iter().flatten().map(|o| words(o)).collect();
    ow.extend(credit.as_deref().map(words));
    let (mut t, mut in_title) = judge(q, &base, &tw, &ow);
    // The title typed out with its guests ("low tide feat mara").
    if credit.is_some() && t < Tier::TitlePrefix && !q.norm.is_empty() && canonical(title).starts_with(&q.norm) {
        (t, in_title) = (Tier::TitlePrefix, true);
    }
    if t < Tier::WordPrefix {
        return (t, in_title, 0.0);
    }
    let spelled = q.toks.iter().filter(|t| !t.optional).all(|t| {
        tw.iter().chain(ow.iter().flatten()).any(|w| {
            w.text.starts_with(t.text.as_str()) || w.pieces.iter().any(|p| p.starts_with(t.text.as_str()))
        })
    });
    (t, in_title, if spelled { SPELLED_BONUS } else { 0.0 })
}

struct Scored<T> {
    item: T,
    score: f64,
}

fn rank<T>(mut v: Vec<Scored<T>>, n: usize) -> Vec<Scored<T>> {
    v.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    v.truncate(n);
    v
}

/// Add a later pass's results: one row per item (its best score), best `n`.
fn merge<T>(into: &mut Vec<Scored<T>>, more: Vec<Scored<T>>, id: fn(&T) -> &str, n: usize) {
    for s in more {
        match into.iter_mut().find(|x| id(&x.item) == id(&s.item)) {
            Some(x) => x.score = x.score.max(s.score),
            None => into.push(s),
        }
    }
    let v = std::mem::take(into);
    *into = rank(v, n);
}

/// Candidate query for one kind. Normal queries take the best bm25 matches;
/// short queries take the most played titles starting with the token.
fn candidates_sql(cols: &str, table: &str, alias: &str, bm25: &str, popular: &str, short: bool) -> String {
    if short {
        format!(
            "SELECT {cols} FROM {table} {alias} WHERE {alias}.pk IN (
                SELECT rowid FROM {table}_fts WHERE {table}_fts MATCH ?1
             ) ORDER BY {popular} LIMIT ?2"
        )
    } else {
        format!(
            "SELECT {cols} FROM {table} {alias} JOIN (
                SELECT rowid AS r FROM {table}_fts WHERE {table}_fts MATCH ?1 ORDER BY {bm25} LIMIT ?2
             ) f ON {alias}.pk = f.r"
        )
    }
}

fn search_artists(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, n: usize, div: i64) -> AppResult<Vec<Scored<Artist>>> {
    let sql = candidates_sql(ARTIST_COLS, "artists", "ar", "rank", "ar.view_count DESC", q.short);
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(params![fts, OTHER_CANDIDATES / div], row_artist)?;
    let mut v = Vec::new();
    for a in rows {
        let a = a?;
        let (t, in_title, bonus) = artist_rate(q, &a.title);
        let s = score(t, in_title, a.view_count, None, a.title.len(), now) + bonus + artist_bias(q, t, &a.title);
        v.push(Scored { item: a, score: s });
    }
    // The name they go by now finds the one the library has them under.
    let typed = crate::identity::fold::fold_artist_as_written(&q.norm);
    if let Some((_, old)) = crate::identity::fold::RENAMED.iter().find(|(new, _)| *new == typed) {
        let mut st = c.prepare_cached(&format!("SELECT {ARTIST_COLS} FROM artists ar WHERE ar.title = ?1 COLLATE NOCASE"))?;
        for a in st.query_map([old], row_artist)? {
            let a = a?;
            let s = score(Tier::Exact, true, a.view_count, None, typed.len(), now) + artist_bias(q, Tier::Exact, &a.title);
            v.retain(|x| x.item.id != a.id);
            v.push(Scored { item: a, score: s });
        }
    }
    Ok(rank(v, n))
}

/// What being an artist adds. While a word is still being typed ("rad") it's
/// most likely a name; a whole word ("heartless") is as likely a song.
fn artist_bias(q: &ParsedQuery, t: Tier, name: &str) -> f64 {
    let half_typed = t == Tier::TitlePrefix
        && q.toks.last().is_some_and(|l| !searchtext::match_forms(name).iter().any(|f| *f == l.text || f == canon(&l.text)));
    if half_typed { 12.0 } else { 3.0 }
}

/// [`rate`] for an artist's name: a name the query spells another way it's
/// written ("juice world" for "Juice WRLD") counts as exact, so the artist
/// is the top result; misspelled, as a typo match at least.
fn artist_rate(q: &ParsedQuery, name: &str) -> (Tier, bool, f64) {
    let r = rate(q, name, &[]);
    if r.0 < Tier::Exact && searchtext::spelled_like(&q.norm, name) {
        (Tier::Exact, true, r.2)
    } else if r.0 < Tier::Fuzzy && searchtext::sounds_like(&q.norm, name) {
        (Tier::Fuzzy, true, r.2)
    } else {
        r
    }
}

/// Credited artists (names in track artist lines with no library artist)
/// whose name matches the query, with the plays of the tracks crediting them.
fn search_credited(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, n: usize, div: i64) -> AppResult<Vec<Scored<Artist>>> {
    if q.short || n == 0 {
        return Ok(Vec::new());
    }
    // Splitting a line into names checks it against every artist, so only
    // the most played distinct lines are split, in library order (a name is
    // written as on the first track that credits it).
    let mut st = c.prepare_cached(
        "SELECT line, plays FROM (
            SELECT t.track_artist AS line, sum(t.view_count) AS plays, min(t.pk) AS first FROM (
                SELECT rowid AS r FROM tracks_fts WHERE tracks_fts MATCH ?1 ORDER BY rank LIMIT ?2
            ) f JOIN tracks t ON t.pk = f.r WHERE t.track_artist IS NOT NULL
            GROUP BY t.track_artist ORDER BY plays DESC LIMIT ?3
         ) ORDER BY first",
    )?;
    let rows: Vec<(Option<String>, u32)> = st
        .query_map(params![format!("track_artist : ({fts})"), TRACK_CANDIDATES / div, CREDITED_LINES / div], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut in_library = c.prepare_cached("SELECT 1 FROM artists WHERE title = ?1 COLLATE NOCASE LIMIT 1")?;
    let mut found: Vec<(String, String, u32, Tier)> = Vec::new();
    for (line, plays) in rows {
        let Some(line) = line else { continue };
        let names = popular::line_credits(c, &line)?;
        // A name with a comma the split cut in two ("Tyler, The Maker"): kept
        // whole when the whole matches the query and neither half does.
        let whole = |n: &str| {
            let (t, in_title) = tier(q, n, &[]);
            in_title && t >= Tier::WordPrefix
        };
        let joined: Vec<String> = popular::comma_pairs(&line, &names)
            .into_iter()
            .filter(|j| whole(j) && j.split(", ").all(|half| !whole(half)))
            .collect();
        for name in names.into_iter().chain(joined) {
            let key = name.to_lowercase();
            if let Some(f) = found.iter_mut().find(|f| f.0 == key) {
                f.2 = f.2.saturating_add(plays);
                continue;
            }
            let (t, in_title, _) = artist_rate(q, &name);
            if !in_title || t == Tier::Partial || in_library.exists([&name])? {
                continue;
            }
            found.push((key, name, plays, t));
        }
    }
    let v = found
        .into_iter()
        .map(|(_, name, plays, t)| {
            let s = score(t, true, plays, None, name.len(), now) + 3.0;
            let artist = Artist {
                id: popular::credit_id(&name),
                sort_title: name.clone(),
                title: name,
                thumb: None,
                art: None,
                view_count: plays,
                summary: None,
                mbid: None,
            };
            Scored { item: artist, score: s }
        })
        .collect();
    Ok(rank(v, n))
}

fn search_albums(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, n: usize, div: i64) -> AppResult<Vec<Scored<Album>>> {
    let sql = candidates_sql(
        ALBUM_COLS,
        "albums",
        "al",
        "bm25(albums_fts, 10.0, 3.0)",
        "al.view_count DESC, al.last_viewed_at DESC",
        q.short,
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(params![fts, OTHER_CANDIDATES / div], row_album)?;
    let mut v = Vec::new();
    for a in rows {
        let a = a?;
        let (t, in_title, bonus) = rate(q, &a.title, &[Some(&a.artist_title)]);
        let s = score(t, in_title, a.view_count, a.last_viewed_at, a.title.len(), now) + bonus + 2.0;
        v.push(Scored { item: a, score: s });
    }
    Ok(rank(v, n))
}

fn search_tracks(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, n: usize, div: i64) -> AppResult<Vec<Scored<Track>>> {
    let sql = candidates_sql(
        TRACK_COLS,
        "tracks",
        "t",
        "bm25(tracks_fts, 10.0, 3.0, 2.0, 3.0)",
        "t.view_count DESC, t.last_viewed_at DESC",
        q.short,
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(params![fts, TRACK_CANDIDATES / div], row_track)?;
    let mut v = Vec::new();
    for tr in rows {
        let tr = tr?;
        let s = track_score(q, &tr, now);
        v.push(Scored { item: tr, score: s });
    }
    Ok(rank(v, n))
}

fn track_score(q: &ParsedQuery, tr: &Track, now: i64) -> f64 {
    let (t, in_title, bonus) = rate(q, &tr.title, &[Some(&tr.artist_title), Some(&tr.album_title), tr.track_artist.as_deref()]);
    score(t, in_title, tr.view_count, tr.last_viewed_at, tr.title.len(), now) + bonus + rating_boost(tr.user_rating) + 1.0
}

/// Songs of an artist the query names that are looked at closely.
const NAMED_SONGS: usize = 60;
/// Boost for a song by the artist the query names, so the ones you play or
/// the world knows come before any song they guest on, however much played.
/// The rest of their songs mix in with those.
const BY_THEM: f64 = 45.0;
const BY_THEM_UNHEARD: f64 = 20.0;
/// Most their best known song gets on top: unplayed songs come best known
/// first, and a couple of plays still beat it.
const BEST_KNOWN: f64 = 8.0;

/// Whether the query is in a title's own name, not only in a bracket or a
/// guest credit after it.
fn in_main_title(q: &ParsedQuery, title: &str) -> bool {
    let (base, _) = searchtext::split_credit(title);
    let main = base.find(['(', '[']).map_or(base.as_str(), |i| base[..i].trim());
    let main = if main.is_empty() { base.as_str() } else { main };
    let (t, in_title, _) = rate(q, main, &[]);
    t >= Tier::Phrase || (t == Tier::WordPrefix && in_title)
}

/// The songs of an artist the query names: played most, then best known.
/// The index finds an artist's songs in no useful order, and only the first
/// few hundred of them, so a big discography is read by itself.
fn named_artist_songs(c: &Connection, q: &ParsedQuery, artist: &Artist, now: i64, n: usize) -> AppResult<Vec<Scored<Track>>> {
    let known: std::collections::HashMap<String, f64> = match popular::global_top(c, &artist.id)? {
        Some(top) => {
            let len = top.songs.len().max(1) as f64;
            let mut m = std::collections::HashMap::new();
            for (i, s) in top.songs.iter().enumerate() {
                m.entry(popular::normalize_title(&s.title)).or_insert(BEST_KNOWN * (1.0 - i as f64 / len));
            }
            m
        }
        None => Default::default(),
    };
    let known_as = |title: &str| known.get(&popular::normalize_title(title)).copied().unwrap_or(0.0);
    let ids = serde_json::to_string(&super::merge::names_of(c, &artist.id)?).unwrap_or_else(|_| "[]".into());
    let mut st = c.prepare_cached(
        "SELECT id, title, view_count, last_viewed_at FROM tracks WHERE artist_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut songs: Vec<(String, f64)> = st
        .query_map([&ids], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?, r.get::<_, Option<i64>>(3)?)))?
        .map(|r| r.map(|(id, title, plays, last)| (id, score(Tier::WordPrefix, false, plays, last, title.len(), now) + known_as(&title))))
        .collect::<Result<_, _>>()?;
    songs.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    songs.truncate(NAMED_SONGS.max(n));
    let ids: Vec<String> = songs.into_iter().map(|s| s.0).collect();
    let v = super::queries::tracks_by_ids(c, &ids)?
        .into_iter()
        .map(|tr| {
            let known = known_as(&tr.title);
            let theirs = if tr.view_count > 0 || known > 0.0 { BY_THEM } else { BY_THEM_UNHEARD };
            // A song named after them ("Northlight" by Northlight) is
            // found by its name already; the boost would put it over them.
            let lift = if matches!(rate(q, &tr.title, &[]).0, Tier::Exact) { 0.0 } else { theirs + known };
            Scored { score: track_score(q, &tr, now) + lift, item: tr }
        })
        .collect();
    Ok(rank(v, n))
}

fn search_playlists(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, n: usize, div: i64) -> AppResult<Vec<Scored<Playlist>>> {
    let sql = candidates_sql(PLAYLIST_COLS, "playlists", "p", "rank", "p.title COLLATE NOCASE", q.short);
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(params![fts, OTHER_CANDIDATES / div], row_playlist)?;
    let mut v = Vec::new();
    for p in rows {
        let p = p?;
        let (t, in_title, bonus) = rate(q, &p.title, &[]);
        let s = score(t, in_title, 0, None, p.title.len(), now) + bonus;
        v.push(Scored { item: p, score: s });
    }
    Ok(rank(v, n))
}

/// How many results of `kind` a search with `filter`/`limit` returns.
fn kind_limit(filter: SearchFilter, limit: Option<u32>, kind: SearchFilter, all_n: usize) -> usize {
    match (filter, limit) {
        // An explicit limit applies to every kind; without one, All gives the
        // short lists (four songs).
        (SearchFilter::All, Some(l)) => (l as usize).clamp(1, 50),
        (SearchFilter::All, _) => all_n,
        (f, l) if f == kind => l.map(|l| l as usize).unwrap_or(FILTER_DEFAULT).clamp(1, 200),
        _ => 0,
    }
}

/// How many songs a search with this filter and limit lists.
pub fn songs_limit(filter: SearchFilter, limit: Option<u32>) -> usize {
    kind_limit(filter, limit, SearchFilter::Songs, ALL_SONGS)
}

/// One pass's results per kind.
#[derive(Default)]
struct Found {
    artists: Vec<Scored<Artist>>,
    albums: Vec<Scored<Album>>,
    songs: Vec<Scored<Track>>,
    playlists: Vec<Scored<Playlist>>,
}

impl Found {
    fn count(&self) -> usize {
        self.artists.len() + self.albums.len() + self.songs.len() + self.playlists.len()
    }
}

/// Per-kind result counts for one search.
#[derive(Clone, Copy)]
struct Limits {
    artists: usize,
    albums: usize,
    songs: usize,
    playlists: usize,
    credited: bool,
    /// Candidates read per kind, as a share of the usual pool (1 or 3).
    pool_div: i64,
}

impl Limits {
    /// The fallback passes rank below everything before them, so they read
    /// a third of the candidates.
    fn fallback(self) -> Self {
        Self { pool_div: 3, ..self }
    }
}

fn run(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, l: Limits) -> AppResult<Found> {
    let mut f = Found::default();
    if l.artists > 0 {
        let mut v = search_artists(c, q, fts, now, l.artists, l.pool_div)?;
        if l.credited {
            v.extend(search_credited(c, q, fts, now, l.artists, l.pool_div)?);
            v = rank(v, l.artists);
        }
        f.artists = v;
    }
    if l.albums > 0 {
        f.albums = search_albums(c, q, fts, now, l.albums, l.pool_div)?;
    }
    if l.songs > 0 {
        f.songs = search_tracks(c, q, fts, now, l.songs, l.pool_div)?;
        if let Some(a) = named_in(c, q, fts, now, &f.artists, l.pool_div)? {
            let theirs = named_artist_songs(c, q, &a, now, l.songs)?;
            // Someone else's song with their name only in brackets
            // ("Skeletons (Mara Venn Reference)") counts like one that
            // credits them: after their best known and played songs.
            let names = super::merge::names_of(c, &a.id)?;
            for s in f.songs.iter_mut().filter(|s| !names.contains(&s.item.artist_id) && !in_main_title(q, &s.item.title)) {
                let tr = &s.item;
                let (_, _, bonus) = rate(q, &tr.title, &[Some(&tr.artist_title), Some(&tr.album_title), tr.track_artist.as_deref()]);
                let credited = score(Tier::WordPrefix, false, tr.view_count, tr.last_viewed_at, tr.title.len(), now) + bonus + rating_boost(tr.user_rating) + 1.0;
                s.score = s.score.min(credited);
            }
            merge(&mut f.songs, theirs, |t| t.id.as_str(), l.songs);
        }
    }
    if l.playlists > 0 {
        f.playlists = search_playlists(c, q, fts, now, l.playlists, l.pool_div)?;
    }
    Ok(f)
}

/// The library artist the query names, spelled as it may be ("juice world").
/// `found`: the artists already looked up (none on the Songs chip).
fn named_in(c: &Connection, q: &ParsedQuery, fts: &str, now: i64, found: &[Scored<Artist>], div: i64) -> AppResult<Option<Artist>> {
    if q.short {
        return Ok(None);
    }
    let looked;
    let list = if found.is_empty() {
        looked = search_artists(c, q, fts, now, 3, div)?;
        &looked[..]
    } else {
        found
    };
    Ok(list
        .iter()
        .find(|a| artist_rate(q, &a.item.title).0 == Tier::Exact && popular::credit_key(&a.item.id).is_none())
        .map(|a| a.item.clone()))
}

fn merge_found(into: &mut Found, more: Found, l: Limits) {
    merge(&mut into.artists, more.artists, |a| a.id.as_str(), l.artists);
    merge(&mut into.albums, more.albums, |a| a.id.as_str(), l.albums);
    merge(&mut into.songs, more.songs, |t| t.id.as_str(), l.songs);
    merge(&mut into.playlists, more.playlists, |p| p.id.as_str(), l.playlists);
}

/// True when word `i` can match something in the library: as typed, in a
/// spelling, or through `extra` (split forms; typos once that pass ran).
fn in_library(q: &ParsedQuery, i: usize, v: &Vocab, extra: &Extra) -> bool {
    let t = &q.toks[i];
    v.has_prefix(&t.text)
        || searchtext::variants(&t.text).any(|s| v.contains(s))
        || (t.pieces.len() > 1 && t.pieces.last().is_some_and(|p| v.has_prefix(p)))
        || extra.alts.get(i).is_some_and(|a| !a.is_empty())
}

/// The query with each word that matches nothing in the library replaced
/// by its closest library word; None when no word changed.
fn correction(q: &ParsedQuery, v: &Vocab, fuzzy: &[Vec<String>], extra: &Extra) -> Option<String> {
    let mut changed = false;
    let words: Vec<String> = q
        .toks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            match fuzzy.get(i).and_then(|f| f.first()) {
                Some(best) if !t.optional && !in_library(q, i, v, extra) => {
                    changed = true;
                    best.clone()
                }
                _ => t.text.clone(),
            }
        })
        .collect();
    changed.then(|| words.join(" "))
}

/// Run a search on a read connection. `generation` keys the vocab cache;
/// `typos` allows the typo fallback.
// The read connection, its cache keys and the request: one call site.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_conn(
    c: &Connection,
    vocab: &VocabCache,
    generation: u64,
    query: &str,
    filter: SearchFilter,
    limit: Option<u32>,
    now: i64,
    credited: bool,
    typos: bool,
) -> AppResult<SearchResults> {
    let start = Instant::now();
    let mut out = SearchResults::default();
    let q = parse_query(query);
    let Some(typed) = q.fts.clone() else {
        out.took_ms = start.elapsed().as_secs_f64() * 1000.0;
        return Ok(out);
    };
    let l = Limits {
        artists: kind_limit(filter, limit, SearchFilter::Artists, ALL_SHELF),
        albums: kind_limit(filter, limit, SearchFilter::Albums, ALL_SHELF),
        songs: kind_limit(filter, limit, SearchFilter::Songs, ALL_SONGS),
        playlists: kind_limit(filter, limit, SearchFilter::Playlists, ALL_SHELF),
        credited,
        pool_div: 1,
    };

    let vocab = if q.short {
        None
    } else {
        vocab.get(c, generation).map_err(|e| tracing::warn!("search vocab: {e}")).ok()
    };
    // Pass 1: the words as typed, their spellings, and the forms the index
    // splits or joins differently.
    let mut extra = Extra::default();
    if let Some(v) = &vocab {
        extra.alts = q.toks.iter().map(|t| if t.pieces.len() > 1 { Vec::new() } else { v.splits(&t.text) }).collect();
        extra.joins = q.toks.windows(2).map(|w| v.has_prefix(&format!("{}{}", w[0].text, w[1].text))).collect();
    }
    extra.spelled = q.toks.iter().map(|t| if t.optional { None } else { searchtext::spelled_out(&t.text) }).collect();
    let fts = if q.short { typed } else { build_fts(&q, &extra).unwrap_or(typed) };
    let mut found = run(c, &q, &fts, now, l)?;

    // Pass 2: typos, only when the words as typed found little and one of
    // them is nowhere in the library (or nothing at all was found). A query
    // of real library words is not "corrected", and it keeps typing fast.
    let unknown_word = |v: &Vocab| (0..q.toks.len()).any(|i| !q.toks[i].optional && !in_library(&q, i, v, &extra));
    let want_typos = |v: &Vocab| found.count() == 0 || unknown_word(v);
    if let (true, Some(v)) = (typos && found.count() < FUZZY_BELOW && !q.short, &vocab)
        && want_typos(v)
    {
        let fuzzy: Vec<Vec<String>> = q
            .toks
            .iter()
            .map(|t| if t.optional { Vec::new() } else { v.fuzzy(&t.text) })
            .collect();
        if fuzzy.iter().any(|f| !f.is_empty()) {
            let mut wide = extra.clone();
            for (i, f) in fuzzy.iter().enumerate() {
                if let Some(a) = wide.alts.get_mut(i) {
                    a.extend(f.iter().cloned());
                }
            }
            let before = found.count();
            if let Some(e) = build_fts(&q, &wide) {
                let more = run(c, &q, &e, now, l.fallback())?;
                merge_found(&mut found, more, l);
            }
            if found.count() > before {
                out.corrected = correction(&q, v, &fuzzy, &extra);
            }
            extra = wide;
        }
    }

    // Pass 3, when nothing matched every word: leave out the words the
    // library has nowhere (in any spelling); failing that, one word at a
    // time. The words left must match whole words (the last may be the
    // start of a title's word, still being typed): "juice wrld" in a library
    // without him finds nothing, not songs crediting "The WRLDFMS".
    if found.count() == 0 && !q.short {
        let unknown: Vec<usize> = match &vocab {
            Some(v) => (0..q.toks.len()).filter(|&i| !q.toks[i].optional && !in_library(&q, i, v, &extra)).collect(),
            None => Vec::new(),
        };
        let some_left = q.toks.iter().enumerate().any(|(i, t)| !t.optional && !unknown.contains(&i));
        let whole = Extra { whole: true, ..extra.clone() };
        let e = if !unknown.is_empty() && some_left {
            build_fts(&q, &Extra { skip: unknown, ..whole })
        } else {
            drop_one_fts(&q, &whole)
        };
        if let Some(e) = e {
            let more = run(c, &q, &e, now, l.fallback())?;
            merge_found(&mut found, more, l);
            out.partial = found.count() > 0;
        }
    }

    let mut top: Option<(f64, SearchHit)> = None;
    let mut consider = |score: f64, hit: SearchHit| {
        if top.as_ref().is_none_or(|(s, _)| score > *s) {
            top = Some((score, hit));
        }
    };
    let hit = |kind| SearchHit { kind, artist: None, album: None, track: None, playlist: None };
    if let Some(f) = found.artists.first() {
        consider(f.score, SearchHit { artist: Some(f.item.clone()), ..hit(SearchKind::Artist) });
    }
    if let Some(f) = found.albums.first() {
        consider(f.score, SearchHit { album: Some(f.item.clone()), ..hit(SearchKind::Album) });
    }
    if let Some(f) = found.songs.first() {
        consider(f.score, SearchHit { track: Some(f.item.clone()), ..hit(SearchKind::Track) });
    }
    if let Some(f) = found.playlists.first() {
        consider(f.score, SearchHit { playlist: Some(f.item.clone()), ..hit(SearchKind::Playlist) });
    }
    out.artists = super::merge::show_joined(c, found.artists.into_iter().map(|s| s.item).collect())?;
    out.albums = found.albums.into_iter().map(|s| s.item).collect();
    out.songs = found.songs.into_iter().map(|s| s.item).collect();
    out.playlists = found.playlists.into_iter().map(|s| s.item).collect();
    if filter == SearchFilter::All {
        out.top = top.map(|(_, h)| h);
        if let Some(a) = out.top.as_mut().and_then(|h| h.artist.as_mut())
            && let Some(shown) = super::merge::show_joined(c, vec![a.clone()])?.pop()
        {
            *a = shown;
        }
    }
    out.took_ms = start.elapsed().as_secs_f64() * 1000.0;
    Ok(out)
}

/// The artist a query names: the first artist result whose name is the
/// query (as search reads both), or starts with it word for word with only
/// the last word cut short ("kid cud" names Kid Cudi; "kid" names no one).
pub fn named_artist(query: &str, artists: &[Artist]) -> Option<String> {
    let q = parse_query(query);
    let n = q.norm.split(' ').count();
    artists
        .iter()
        .find(|a| match tier(&q, &a.title, &[]) {
            (Tier::Exact, _) => true,
            (Tier::TitlePrefix, _) => canonical(&a.title).split(' ').count() == n,
            _ => false,
        })
        .map(|a| a.title.clone())
}

/// Load the typo vocabulary for the current library generation.
pub(crate) fn warm(db: &DbHandle, c: &Connection) -> AppResult<()> {
    db.inner.vocab.force(c, db.generation())
}

/// Search the local index.
pub fn search(db: &DbHandle, query: &str, filter: SearchFilter, limit: Option<u32>) -> AppResult<SearchResults> {
    let generation = db.generation();
    let credited = db.link_featured();
    let typos = db.search_typos();
    db.read(|c| search_conn(c, &db.inner.vocab, generation, query, filter, limit, now_s(), credited, typos))
}

// ---------------------------------------------------------------- server fallback

/// How long to wait for the server before answering from the cache.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(4);
/// Items per kind asked of the server.
const REMOTE_LIMIT: u32 = 30;

/// Rank server matches with the same rules as the local index and shape
/// them like a local result (`source: server`).
pub fn rank_remote(
    query: &str,
    filter: SearchFilter,
    limit: Option<u32>,
    hits: RemoteHits,
    now: i64,
) -> SearchResults {
    let start = Instant::now();
    let q = parse_query(query);
    let mut out = SearchResults { source: SearchSource::Server, ..Default::default() };
    if q.fts.is_none() {
        return out;
    }
    let n_for = |kind: SearchFilter, all_n: usize| kind_limit(filter, limit, kind, all_n);
    let mut top: Option<(f64, SearchHit)> = None;
    let mut consider = |score: f64, hit: SearchHit| {
        if top.as_ref().is_none_or(|(s, _)| score > *s) {
            top = Some((score, hit));
        }
    };
    let hit = |kind| SearchHit { kind, artist: None, album: None, track: None, playlist: None };

    let artists = rank(
        hits.artists
            .into_iter()
            .map(|a| {
                let (t, in_title, bonus) = artist_rate(&q, &a.title);
                let score = score(t, in_title, a.view_count, None, a.title.len(), now) + bonus + artist_bias(&q, t, &a.title);
                Scored { item: a, score }
            })
            .collect(),
        n_for(SearchFilter::Artists, ALL_SHELF),
    );
    if let Some(f) = artists.first() {
        consider(f.score, SearchHit { artist: Some(f.item.clone()), ..hit(SearchKind::Artist) });
    }
    let albums = rank(
        hits.albums
            .into_iter()
            .map(|a| {
                let (t, in_title, bonus) = rate(&q, &a.title, &[Some(&a.artist_title)]);
                let score = score(t, in_title, a.view_count, a.last_viewed_at, a.title.len(), now) + bonus + 2.0;
                Scored { item: a, score }
            })
            .collect(),
        n_for(SearchFilter::Albums, ALL_SHELF),
    );
    if let Some(f) = albums.first() {
        consider(f.score, SearchHit { album: Some(f.item.clone()), ..hit(SearchKind::Album) });
    }
    let songs = rank(
        hits.tracks
            .into_iter()
            .map(|tr| {
                let (t, in_title, bonus) = rate(
                    &q,
                    &tr.title,
                    &[Some(&tr.artist_title), Some(&tr.album_title), tr.track_artist.as_deref()],
                );
                let score = score(t, in_title, tr.view_count, tr.last_viewed_at, tr.title.len(), now) + bonus + rating_boost(tr.user_rating) + 1.0;
                Scored { item: tr, score }
            })
            .collect(),
        n_for(SearchFilter::Songs, ALL_SONGS),
    );
    if let Some(f) = songs.first() {
        consider(f.score, SearchHit { track: Some(f.item.clone()), ..hit(SearchKind::Track) });
    }
    let playlists = rank(
        hits.playlists
            .into_iter()
            .map(|p| {
                let (t, in_title, bonus) = rate(&q, &p.title, &[]);
                let score = score(t, in_title, 0, None, p.title.len(), now) + bonus;
                Scored { item: p, score }
            })
            .collect(),
        n_for(SearchFilter::Playlists, ALL_SHELF),
    );
    if let Some(f) = playlists.first() {
        consider(f.score, SearchHit { playlist: Some(f.item.clone()), ..hit(SearchKind::Playlist) });
    }
    out.artists = artists.into_iter().map(|s| s.item).collect();
    out.albums = albums.into_iter().map(|s| s.item).collect();
    out.songs = songs.into_iter().map(|s| s.item).collect();
    out.playlists = playlists.into_iter().map(|s| s.item).collect();
    if filter == SearchFilter::All {
        out.top = top.map(|(_, h)| h);
    }
    out.took_ms = start.elapsed().as_secs_f64() * 1000.0;
    out
}

/// Search the local index, or the server until the first library sync has
/// finished (the cache may be missing most of the library until then). Any server failure (offline, slow, error) falls back to the
/// cache, so search always answers.
pub async fn search_with_fallback(
    db: &DbHandle,
    query: &str,
    filter: SearchFilter,
    limit: Option<u32>,
) -> AppResult<SearchResults> {
    let local = |db: DbHandle, query: String| async move {
        tokio::task::spawn_blocking(move || search(&db, &query, filter, limit))
            .await
            .map_err(|e| crate::error::AppError::Internal(e.to_string()))?
    };
    let has_terms = parse_query(query).fts.is_some();
    let remote = db.remote_search().filter(|_| has_terms);
    let Some(remote) = remote else {
        return local(db.clone(), query.to_string()).await;
    };
    let sync_state = db.read_async(super::store::sync_state).await?;
    if sync_state.as_ref().is_some_and(|s| s.last_sync_at.is_some()) {
        return local(db.clone(), query.to_string()).await;
    }
    let started = Instant::now();
    let section = sync_state.map(|s| s.section_id);
    let clipped: String = query.trim().chars().take(MAX_QUERY_CHARS).collect();
    match tokio::time::timeout(REMOTE_TIMEOUT, remote.search(&clipped, section.as_deref(), REMOTE_LIMIT)).await {
        Ok(Ok(hits)) => {
            let mut r = rank_remote(query, filter, limit, hits, now_s());
            r.took_ms = started.elapsed().as_secs_f64() * 1000.0;
            Ok(r)
        }
        Ok(Err(e)) => {
            tracing::debug!("server search failed, using cache: {}", e.kind());
            local(db.clone(), query.to_string()).await
        }
        Err(_) => {
            tracing::debug!("server search timed out, using cache");
            local(db.clone(), query.to_string()).await
        }
    }
}

// ---------------------------------------------------------------- completions

/// Query completions shown above the direct results while typing.
pub const COMPLETIONS_MAX: usize = 4;
/// Names read per kind before de-duplicating.
const COMPLETION_CANDIDATES: i64 = 24;

/// Whole artist, album and track names that start with the typed words,
/// most played first, de-duplicated case- and diacritic-insensitively.
/// Playlist names are left out: a completion runs a search, and a playlist
/// name rarely finds more than the playlist itself.
pub fn completions(c: &Connection, query: &str, limit: usize) -> AppResult<Vec<String>> {
    let q = parse_query(query);
    let pieces: Vec<&str> = q.toks.iter().flat_map(|t| t.pieces.iter().map(String::as_str)).collect();
    if q.fts.is_none() || pieces.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    // A phrase anchored at the start of the title, its last word a prefix.
    let fts = format!("title : ^{}*", quote(&pieces.join(" ")));
    let mut cands: Vec<(String, u32)> = Vec::new();
    for table in ["artists", "albums", "tracks"] {
        let sql = format!(
            "SELECT title, view_count FROM {table} WHERE pk IN (
                SELECT rowid FROM {table}_fts WHERE {table}_fts MATCH ?1
             ) ORDER BY view_count DESC LIMIT ?2"
        );
        let mut st = c.prepare_cached(&sql)?;
        let rows = st.query_map(params![fts, COMPLETION_CANDIDATES], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?;
        for r in rows {
            cands.push(r?);
        }
    }
    // Stable sort: on equal plays, shorter names first, then artists before
    // albums before tracks.
    cands.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.chars().count().cmp(&b.0.chars().count())));
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (title, _) in cands {
        let norm = canonical(&title);
        if !norm.starts_with(&q.norm) || !seen.insert(norm) {
            continue;
        }
        out.push(title);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- recents

/// Items opened from search that are remembered.
pub const RECENTS_MAX: i64 = 20;

fn kind_str(k: SearchKind) -> &'static str {
    match k {
        SearchKind::Artist => "artist",
        SearchKind::Album => "album",
        SearchKind::Track => "track",
        SearchKind::Playlist => "playlist",
    }
}

/// Remember an item opened from search: newest first, one entry per item,
/// capped at [`RECENTS_MAX`].
pub fn recent_add(c: &Connection, kind: SearchKind, id: &str) -> AppResult<()> {
    if id.is_empty() {
        return Ok(());
    }
    // Delete and insert (not upsert) so a reopened item also gets a new
    // rowid, which breaks ties between opens in the same millisecond.
    recent_remove(c, kind, id)?;
    c.execute(
        "INSERT INTO search_recents (kind, id, opened_at) VALUES (?1, ?2, ?3)",
        params![kind_str(kind), id, now_ms()],
    )?;
    c.execute(
        "DELETE FROM search_recents WHERE rowid NOT IN (
            SELECT rowid FROM search_recents ORDER BY opened_at DESC, rowid DESC LIMIT ?1)",
        [RECENTS_MAX],
    )?;
    Ok(())
}

pub fn recent_remove(c: &Connection, kind: SearchKind, id: &str) -> AppResult<()> {
    c.execute("DELETE FROM search_recents WHERE kind = ?1 AND id = ?2", params![kind_str(kind), id])?;
    Ok(())
}

/// Remembered items, newest first. Items no longer in the library are
/// skipped (they come back if the item does).
pub fn recent_list(c: &Connection) -> AppResult<Vec<SearchHit>> {
    let mut st = c.prepare_cached("SELECT kind, id FROM search_recents ORDER BY opened_at DESC, rowid DESC")?;
    let keys = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let hit = |kind| SearchHit { kind, artist: None, album: None, track: None, playlist: None };
    let mut out = Vec::new();
    for (kind, id) in keys {
        let found = match kind.as_str() {
            "artist" => one(c, &format!("SELECT {ARTIST_COLS} FROM artists ar WHERE ar.id = ?1"), &id, row_artist)?
                .map(|a| SearchHit { artist: Some(a), ..hit(SearchKind::Artist) }),
            "album" => one(c, &format!("SELECT {ALBUM_COLS} FROM albums al WHERE al.id = ?1"), &id, row_album)?
                .map(|a| SearchHit { album: Some(a), ..hit(SearchKind::Album) }),
            "track" => one(c, &format!("SELECT {TRACK_COLS} FROM tracks t WHERE t.id = ?1"), &id, row_track)?
                .map(|t| SearchHit { track: Some(t), ..hit(SearchKind::Track) }),
            "playlist" => one(c, &format!("SELECT {PLAYLIST_COLS} FROM playlists p WHERE p.id = ?1"), &id, row_playlist)?
                .map(|p| SearchHit { playlist: Some(p), ..hit(SearchKind::Playlist) }),
            _ => None,
        };
        out.extend(found);
    }
    Ok(out)
}

fn one<T>(
    c: &Connection,
    sql: &str,
    id: &str,
    row: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> AppResult<Option<T>> {
    let mut st = c.prepare_cached(sql)?;
    let mut rows = st.query_map([id], row)?;
    Ok(rows.next().transpose()?)
}

pub fn recent_clear(c: &Connection) -> AppResult<()> {
    c.execute("DELETE FROM search_recents", [])?;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn edit_distance_one() {
        assert!(within_one_edit(&chars("beatles"), &chars("beatls")));
        assert!(within_one_edit(&chars("beatles"), &chars("beatlles")));
        assert!(within_one_edit(&chars("beatles"), &chars("beatlez")));
        assert!(within_one_edit(&chars("radiohead"), &chars("raidohead")));
        assert!(within_one_edit(&chars("abc"), &chars("abc")));
        assert!(!within_one_edit(&chars("beatles"), &chars("btales")));
        assert!(!within_one_edit(&chars("abc"), &chars("abcde")));
    }

    #[test]
    fn normalizes_diacritics_and_case() {
        assert_eq!(normalize("Beyoncé"), "beyonce");
        assert_eq!(normalize("Sigur Rós"), "sigur ros");
        assert_eq!(tokens(&normalize("XY/ZW, Back in Blue!")), vec!["xy", "zw", "back", "in", "blue"]);
    }

    #[test]
    fn parse_neutralizes_fts_syntax() {
        // Outside the quotes only our own syntax is left: parentheses, `*`
        // and OR; inside, only folded word characters.
        fn safe(f: &str) -> bool {
            let mut outside = String::new();
            for (i, part) in f.split('"').enumerate() {
                if i % 2 == 1 {
                    if !part.chars().all(|c| c.is_alphanumeric() || c == ' ') {
                        return false;
                    }
                } else {
                    outside.push_str(part);
                }
            }
            outside.replace("OR", "").replace("AND", "").chars().all(|c| matches!(c, '(' | ')' | '*' | ' '))
        }
        for raw in ["\"", "*", "-", "NEAR(a b)", "a OR b", "title:x", "(((", "^a", "a + b", "\"unterminated", "NOT", "--", "x & y"] {
            let q = parse_query(raw);
            if q.short {
                assert_eq!(q.fts.as_deref(), Some(format!("title : ^\"{}\"*", q.tokens[0]).as_str()));
            } else if let Some(f) = &q.fts {
                assert!(safe(f), "{raw} → {f}");
            }
        }
        assert_eq!(parse_query("").fts, None);
        assert_eq!(parse_query("   --- ").fts, None);
        assert_eq!(parse_query(" & ").fts, None);
        let q = parse_query("Beyoncé halo");
        assert_eq!(q.fts.as_deref(), Some("\"beyonce\"* AND \"halo\"*"));
        let q = parse_query("thru the nite");
        assert_eq!(q.fts.as_deref(), Some("(\"thru\"* OR \"through\") AND (\"nite\"* OR \"night\")"));
        assert_eq!(q.norm, "through the night");
        let q = parse_query("don't");
        assert_eq!(q.fts.as_deref(), Some("(\"dont\"* OR \"don t\"*)"));
        // "and" (or "&") between words is not required; as the last word it
        // may be the start of another word.
        let q = parse_query("salt & pepper");
        assert_eq!(q.fts.as_deref(), Some("\"salt\"* AND \"pepper\"*"));
        assert!(parse_query("rock and").fts.unwrap().contains("\"and\"*"));
        let q = parse_query("beatls");
        let e = Extra { alts: vec![vec!["beatles".into()]], ..Default::default() };
        assert_eq!(build_fts(&q, &e).as_deref(), Some("(\"beatls\"* OR \"beatles\")"));
        let q = parse_query("kay q");
        let e = Extra { joins: vec![true], ..Default::default() };
        assert_eq!(build_fts(&q, &e).as_deref(), Some("((\"kay\"* AND \"q\"*) OR \"kayq\"*)"));
        let q = parse_query("red sky blue");
        assert_eq!(drop_one_fts(&q, &Extra::default()).as_deref(), Some("(\"sky\"* AND \"blue\"*) OR (\"red\"* AND \"blue\"*) OR (\"red\"* AND \"sky\"*)"));
        // Small words between others are not required.
        assert_eq!(parse_query("the sky of blue").fts.as_deref(), Some("\"sky\"* AND \"blue\"*"));
        let q = parse_query("Ré");
        assert!(q.short);
        assert_eq!(q.fts.as_deref(), Some("title : ^\"re\"*"));
        assert!(!parse_query("ab cd").short);
        let long = "a".repeat(10_000);
        let q = parse_query(&long);
        assert!(q.tokens[0].chars().count() <= MAX_TOKEN_CHARS);
    }

    #[test]
    fn tiers_follow_spellings_parts_and_phrases() {
        let q = parse_query("thru the high");
        assert_eq!(tier(&q, "Through the High Grass", &[]).0, Tier::TitlePrefix);
        assert_eq!(tier(&q, "Through The High", &[]).0, Tier::Exact);
        let q = parse_query("this one here");
        assert_eq!(tier(&q, "And They Came Back / This One Here", &[]).0, Tier::TitlePrefix);
        assert_eq!(tier(&q, "Was This the One Here", &[]).0, Tier::WordPrefix);
        assert_eq!(tier(&q, "Oh This One Here Again", &[]).0, Tier::Phrase);
        let q = parse_query("hold lemonaed");
        assert_eq!(tier(&q, "Hold Lemonade", &[]).0, Tier::Fuzzy);
        let q = parse_query("hold nothing");
        assert_eq!(tier(&q, "Hold Up", &[]).0, Tier::Partial);
        let q = parse_query("kay q");
        assert_eq!(tier(&q, "Kayq", &[]).0, Tier::WordPrefix);
        let q = parse_query("risky");
        assert_eq!(tier(&q, "Ri$ky", &[]).0, Tier::Exact);
        assert!(Tier::Exact > Tier::TitlePrefix && Tier::TitlePrefix > Tier::Phrase && Tier::Phrase > Tier::WordPrefix);
        assert!(Tier::WordPrefix > Tier::Fuzzy && Tier::Fuzzy > Tier::Partial);
    }

    #[test]
    fn exact_spelling_then_shorthand_then_typo_then_partial() {
        let now = 1_000_000_000;
        let q = parse_query("thru the darkness");
        let s = |title: &str, plays: u32| {
            let (t, in_title, bonus) = rate(&q, title, &[]);
            score(t, in_title, plays, None, 13, now) + bonus
        };
        let order = [s("Thru the Darkness", 0), s("Through the Darkness", 0), s("Thru the Darknes", 0), s("Thru the Day", 0)];
        assert!(order.windows(2).all(|w| w[0] > w[1]), "{order:?}");
        // Plays break a tie.
        assert!(s("Through the Darkness", 10) > s("Through the Darkness", 0));
        let q = parse_query("tyler the creator");
        assert_eq!(tier(&q, "Tyler, The Creator", &[]).0, Tier::Exact);
        assert_eq!(tier(&parse_query("creator tyler"), "Tyler, The Creator", &[]).0, Tier::WordPrefix);
    }

    #[test]
    fn score_tiers_dominate_boosts() {
        let now = 1_000_000_000;
        let fuzzy_hot = score(Tier::Fuzzy, true, 100_000, Some(now), 1, now);
        let prefix_cold = score(Tier::WordPrefix, false, 0, None, 200, now);
        assert!(prefix_cold > fuzzy_hot);
        let exact = score(Tier::Exact, true, 0, None, 50, now);
        let title_prefix_warm = score(Tier::TitlePrefix, true, 40, None, 50, now);
        assert!(exact > title_prefix_warm);
        // Where every word is in the title, a much played song can pass a
        // never played exact title.
        let title_prefix_hot = score(Tier::TitlePrefix, true, 100_000, Some(now), 50, now);
        assert!(title_prefix_hot > exact);
        let elsewhere_hot = score(Tier::WordPrefix, false, 100_000, Some(now), 1, now) + SPELLED_BONUS + 5.0 + 3.0;
        assert!(score(Tier::WordPrefix, true, 0, None, 200, now) > elsewhere_hot);
        assert!(score(Tier::Exact, true, 50, None, 5, now) > score(Tier::Exact, true, 0, None, 5, now));
    }
}
