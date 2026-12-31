//! How songs are written down on each kind of device, in one place. To
//! change what a device uses, change its line here. The scores behind these
//! come from `real_lyrics_accuracy` (transcribe/tests.rs), which writes real
//! songs down every way and compares the words with their real lyrics.

use super::engine::Hints;
use super::model::ModelKind;
use super::second::Size;

/// Where a device hears the voice apart from the music.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceOn {
    /// It hears the song as it is.
    Nowhere,
    /// While a graphics card is in use.
    GraphicsCard,
    /// On its processor. That takes a while, so a song someone is waiting
    /// on is heard as it is first and with the voice apart right after.
    Processor,
}

/// One way of writing songs down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    /// The speech model (one picked in Settings goes before it).
    pub model: ModelKind,
    /// Hear the voice apart from the music.
    pub voice: VoiceOn,
    /// How many readings each stretch is searched with (0: one quick pass).
    pub beam: u8,
    /// Tell the model the song's title and artist first, when it hears the
    /// song in one go. Heard in pieces, it writes them out in place of a verse.
    pub title: bool,
    /// The second listener that says what the words are, once the voice was
    /// heard apart. The smallest size got no more words right than the first
    /// model alone, so it isn't one of the choices.
    pub second: Option<Size>,
}

/// A computer using its graphics card.
pub const GRAPHICS_CARD: Setup = Setup { model: ModelKind::Turbo, voice: VoiceOn::GraphicsCard, beam: 0, title: true, second: Some(Size::Full) };
/// A computer using its processor.
pub const PROCESSOR: Setup = Setup { model: ModelKind::Small, voice: VoiceOn::Nowhere, beam: 0, title: true, second: None };
/// A Platter Bridge: a server's processor, with time to spare at night.
pub const BRIDGE: Setup = Setup { model: ModelKind::Small, voice: VoiceOn::Processor, beam: 0, title: true, second: Some(Size::Compact) };

impl Setup {
    /// This computer's setup.
    pub fn here(gpu: bool) -> Self {
        if gpu { GRAPHICS_CARD } else { PROCESSOR }
    }

    /// What `kind` is told about a song.
    pub fn hints(&self, kind: ModelKind, title: Option<&str>, artist: Option<&str>) -> Hints {
        let mut h = Hints { beam: self.beam, ..Hints::for_song(kind, title, artist) };
        if !self.title {
            h.prompt.clear();
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_decides_what_the_model_is_told() {
        let s = Setup { model: ModelKind::Small, voice: VoiceOn::Nowhere, beam: 5, title: true, second: None };
        let h = s.hints(ModelKind::Small, Some("Song"), Some("Band"));
        assert_eq!((h.beam, h.prompt.as_str()), (5, "Song by Band."));
        let h = Setup { title: false, beam: 0, ..s }.hints(ModelKind::Turbo, Some("Song"), Some("Band"));
        assert_eq!((h.beam, h.prompt.as_str()), (0, ""));
    }
}
