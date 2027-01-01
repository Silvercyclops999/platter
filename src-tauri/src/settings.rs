//! App settings (docs/IPC.md `settings_get` / `settings_set`), plus the few
//! commands the Settings page needs (art cache size and clear, app info).
//!
//! Stored as one JSON value in the db `kv` table. Unknown or missing fields
//! fall back to defaults, so older and newer builds can share a database.
//! Values are pushed to the parts of the core that use them ([`Live`]) at
//! startup and on every change; player settings go through the player.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::audio::player::PlayerHandle;
use crate::audio::dsp::{CrossfadeMode, EQ_BANDS, Leveling, LoudLevel};
use crate::audio::eqprofile::{self, EqChoice, EqOutput, EqProfile};
use crate::audio::queue::ShuffleStyle;
use crate::bridge::StreamPrefs;
use crate::db::store::{kv_get, kv_set};
use crate::db::{ArtCache, DbHandle, PopularSource};
use crate::downloads::{self, DownloadQuality};
use crate::error::{AppError, AppResult};
use crate::platform::discord::activity::StatusLine;
use crate::platform::discord::hosts::CoverHost;
use crate::platform::discord::{DiscordSettings, DiscordSwitches};
use crate::platform::{PlatformSettings, Switches};
use crate::tracking::TrackingSettings;

const KEY: &str = "app.settings";

/// The project page opened from About.
pub const REPO_URL: &str = "https://github.com/Silvercyclops999/platter";
/// Where problems get reported (Help, Report an Issue).
pub const ISSUES_URL: &str = "https://github.com/Silvercyclops999/platter/issues";
pub const LICENCE: &str = "GPL-3.0-or-later";

pub const PRECACHE_MIN: u32 = 1;
/// The longest name this computer can show to other devices.
pub const COMPUTER_NAME_MAX: usize = 60;
pub const PRECACHE_MAX: u32 = 50;
pub const ART_CACHE_MIN_MB: u32 = 128;
pub const ART_CACHE_MAX_MB: u32 = 51_200;
const MB: u64 = 1024 * 1024;

/// Streaming quality: the original file, or a transcode cap in kbps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StreamQuality {
    #[default]
    #[serde(rename = "original")]
    Original,
    #[serde(rename = "320")]
    Kbps320,
    #[serde(rename = "256")]
    Kbps256,
    #[serde(rename = "192")]
    Kbps192,
    #[serde(rename = "128")]
    Kbps128,
}

impl StreamQuality {
    /// The cap in kbps, or None for the original file.
    pub fn kbps(self) -> Option<u32> {
        match self {
            Self::Original => None,
            Self::Kbps320 => Some(320),
            Self::Kbps256 => Some(256),
            Self::Kbps192 => Some(192),
            Self::Kbps128 => Some(128),
        }
    }
}

/// The visualizer's picture, remembered (not a setting row): Grooves, the
/// record in the cover's colours; Blur, the cover's colours as soft shapes;
/// Bars (shown as Ring), a record with a ring of level marks round it;
/// Cover, just the album art.
/// Styles from before the rework read as Grooves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VisualizerStyle {
    #[default]
    #[serde(alias = "sleeve", alias = "glow", alias = "ink", alias = "light", alias = "analyser", alias = "meters", alias = "scope")]
    Grooves,
    Blur,
    Bars,
    Cover,
}

/// Phone stream quality over mobile data. Auto keeps the original file
/// when it is lossless and under 1.5 Mbps, else streams at 320 kbps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MobileQuality {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "original")]
    Original,
    #[serde(rename = "320")]
    Kbps320,
    #[serde(rename = "256")]
    Kbps256,
    #[serde(rename = "192")]
    Kbps192,
    #[serde(rename = "128")]
    Kbps128,
}

impl MobileQuality {
    /// The bitrate below which a lossless original plays as it is on Auto.
    pub const AUTO_ORIGINAL_UNDER_KBPS: u32 = 1500;

    /// The cap for a song of `bitrate_kbps` (lossless or not), or None for
    /// the original file.
    pub fn cap_kbps(self, lossless: bool, bitrate_kbps: u32) -> Option<u32> {
        match self {
            Self::Auto if lossless && bitrate_kbps < Self::AUTO_ORIGINAL_UNDER_KBPS => None,
            Self::Auto => Some(320),
            Self::Original => None,
            Self::Kbps320 => Some(320),
            Self::Kbps256 => Some(256),
            Self::Kbps192 => Some(192),
            Self::Kbps128 => Some(128),
        }
    }
}

/// When the phone shows the playing song's words as a card in the car
/// (a Live Activity; CarPlay shows it on its Home screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CarWords {
    /// Only while CarPlay is connected.
    #[default]
    Car,
    /// Also on the Lock Screen whenever a song plays.
    Always,
    Off,
}

/// How many recently played songs a phone may keep for offline play.
pub const PHONE_KEEP_RECENT_CHOICES: [u32; 6] = [0, 25, 50, 100, 250, 500];
/// Room for the songs kept on the Apple Watch, in GB.
pub const PHONE_WATCH_ROOM_CHOICES: [u32; 4] = [1, 2, 4, 8];

/// Reduce motion: follow the OS, or force it on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReduceMotion {
    #[default]
    System,
    On,
    Off,
}

/// The Theme setting: a built-in theme, or follow the computer's light or
/// dark mode (System). The UI holds the token values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    /// Classic dark (the default before Studio).
    Dark,
    Light,
    System,
    Midnight,
    Forest,
    Sand,
    /// Platter's own look: warm graphite with a brass accent.
    #[default]
    Studio,
    /// Studio on true black, for OLED screens.
    StudioBlack,
    /// Studio's light look: cream paper and ink.
    Sleeve,
}

/// Theme for settings saved before Studio existed (they were on Classic dark).
fn legacy_layout() -> crate::themes::Layout {
    crate::themes::Layout::default()
}

fn legacy_theme() -> ThemeMode {
    ThemeMode::Dark
}

/// Accent for settings saved before Studio existed.
fn legacy_accent() -> String {
    "ivory".into()
}

/// Record-player motion for settings saved before Studio: off, so a kept look stays as it was.
fn legacy_record_motion() -> RecordMotion {
    RecordMotion::Off
}

/// The Console layout's table columns after the name, which is always shown.
pub const CONSOLE_COLUMNS: &[&str] = &["artist", "album", "year", "format", "length", "plays"];
pub const CONSOLE_DEFAULT_COLUMNS: &[&str] = &["artist", "album", "year", "format", "length"];
pub const CONSOLE_TREE_DEFAULT: u32 = 240;
pub const CONSOLE_TREE_MIN: u32 = 180;
pub const CONSOLE_TREE_MAX: u32 = 400;
pub const CONSOLE_DETAILS_DEFAULT: u32 = 300;
pub const CONSOLE_DETAILS_MIN: u32 = 240;
pub const CONSOLE_DETAILS_MAX: u32 = 440;

/// Console columns: known ones, each once.
fn clean_console_columns(c: &[String]) -> AppResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for col in c {
        if !CONSOLE_COLUMNS.contains(&col.as_str()) {
            return Err(AppError::Invalid("Pick columns from the ones offered.".into()));
        }
        if !out.contains(col) {
            out.push(col.clone());
        }
    }
    Ok(out)
}

/// A Console sort: empty, or a column (the name or a table column) with an optional "-" for descending.
fn console_sort_ok(s: &str) -> bool {
    let col = s.strip_prefix('-').unwrap_or(s);
    s.is_empty() || col == "name" || CONSOLE_COLUMNS.contains(&col)
}

/// The Turntable layout's player column width on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColumnSize {
    Small,
    #[default]
    Medium,
    Large,
}

/// What record-player motion is on: full screen now playing only, also the side panel, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordMotion {
    #[default]
    Full,
    Both,
    Off,
}

/// Light from the playing cover on the now playing area: on, softer, or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CoverLight {
    #[default]
    On,
    Less,
    Off,
}

pub(crate) fn yes() -> bool {
    true
}

/// Deserialize a field that can be absent (leave alone) or null (clear).
fn some_or_null<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Which Plex star ratings count as liked. Liking always writes five stars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LikedMeans {
    /// Five stars (Plex rating 10).
    #[default]
    Five,
    /// Four stars or more (Plex rating 8 and up).
    FourUp,
}

impl LikedMeans {
    pub fn min_rating(self) -> f64 {
        match self {
            Self::Five => crate::db::likes::LIKED_RATING,
            Self::FourUp => 8.0,
        }
    }
}

/// When track rows show the like control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LikeControlRows {
    /// Liked songs always; the rest on hover or focus.
    #[default]
    Hover,
    Always,
    Off,
}

/// Whether the lyrics view opens by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LyricsMode {
    /// A song with synced lyrics starting while now playing is open opens
    /// the lyrics view.
    #[default]
    AutoShow,
    /// The lyrics view only opens from its button.
    Off,
}

/// Whether songs tagged explicit play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExplicitContent {
    #[default]
    Allowed,
    /// Left out of albums, playlists and anything else that plays, with a toast.
    Filtered,
}

/// "Share unreleased music": the rule for demos, leaks and other unreleased
/// songs leaving this computer. Choosing it in Settings sets each feature's
/// own switch (those stay the exceptions); stored so the choice shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnreleasedSharing {
    Never,
    /// Platter asks where it can; otherwise each feature's own choice.
    #[default]
    Ask,
    Always,
}

/// What plays when the queue runs out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QueueEnd {
    /// Similar music follows (from the mix engine's radio).
    #[default]
    KeepPlaying,
    /// The context rewinds to its first song and stops.
    Stop,
}

/// The key that shows jump hints in keyboard power mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HintKey {
    #[default]
    #[serde(rename = "f")]
    F,
    #[serde(rename = "h")]
    H,
    #[serde(rename = ";")]
    Semicolon,
    #[serde(rename = "'")]
    Quote,
}

/// Hours between daylist refreshes the setting offers.
pub const DAYLIST_HOURS: [u32; 3] = [1, 3, 6];

/// Missing fields (settings saved by an older build) take their defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Skip the local listen log (the server still gets reports unless
    /// `report_plays` is off).
    pub private_session: bool,
    /// Send now-playing and finished-play reports to each song's server.
    /// Saved as `reportToPlex` by earlier builds.
    #[serde(alias = "reportToPlex")]
    pub report_plays: bool,
    /// Linear slider value, 0..1.
    pub volume: f32,
    /// How shuffle orders tracks (spread keeps an artist's songs apart).
    pub shuffle_style: ShuffleStyle,
    /// Streaming quality on the local connection.
    pub quality_home: StreamQuality,
    /// Streaming quality over remote access or the relay.
    pub quality_away: StreamQuality,
    /// Smaller streams for a while when songs keep stopping to load away
    /// from home.
    pub ease_on_weak_signal: bool,
    /// Show the format badge (codec, bit depth, sample rate).
    pub show_format_badge: bool,
    /// The player bar's badge that opens the signal path.
    pub signal_path_badge: bool,
    /// Albums and playlists resume where they were left.
    pub resume_contexts: bool,
    /// Upcoming tracks kept on disk, 1 to 50.
    pub precache_count: u32,
    /// What ranks the artist page's Popular list.
    pub popular_source: PopularSource,
    /// Artwork cache size in MB.
    pub art_cache_mb: u32,
    /// Album and artist headers tint from artwork.
    pub artwork_colours: bool,
    pub reduce_motion: ReduceMotion,
    /// Studio for new installs; settings saved without it were on Classic dark.
    #[serde(default = "legacy_theme")]
    pub theme: ThemeMode,
    /// Accent colour: a preset id ("brass" for new installs) or #RRGGBB.
    #[serde(default = "legacy_accent")]
    pub accent: String,
    /// Swap the look for its light or dark partner with the computer's mode.
    /// On for new installs; off for settings saved before it existed.
    #[serde(default)]
    pub follow_system: bool,
    /// The one-time "Try Platter's new look" offer was shown or not needed.
    /// Done for new installs; settings saved before Studio get the offer.
    #[serde(default)]
    pub new_look_offered: bool,
    /// The spinning record and tonearm (off for settings saved before Studio).
    #[serde(default = "legacy_record_motion")]
    pub record_motion: RecordMotion,
    /// The seek bar in now playing is a needle on a groove line (off for
    /// settings saved before Studio).
    #[serde(default)]
    pub tonearm_seek: bool,
    /// Times, formats and counts in Platter's own looks use the readout face.
    #[serde(default = "yes")]
    pub readout_face: bool,
    /// The playing cover's colour as a soft light behind now playing.
    #[serde(default)]
    pub cover_light: CoverLight,
    /// The theme file in use, held whole so it travels in the sync file.
    pub theme_file: Option<crate::themes::ThemeFile>,
    /// Layout options: Index for new installs; settings saved without one
    /// were on Classic (and a stored layout without a frame is Classic).
    #[serde(default = "legacy_layout")]
    pub layout: crate::themes::Layout,
    /// The one-time "Try the Index layout" offer was shown or not needed.
    /// Done for new installs; settings saved before layouts get the offer.
    #[serde(default)]
    pub layout_offered: bool,
    /// The Turntable layout's player column width (this device).
    pub turntable_column: ColumnSize,
    /// The Console layout's table columns after the name, in order (this device).
    pub console_columns: Vec<String>,
    /// The Console table's sort: a column, "-" before it for descending, empty for the list's own order (this device).
    pub console_sort: String,
    /// The Console layout's tree and details pane widths in px (this device).
    pub console_tree: u32,
    pub console_details: u32,
    /// Appearance shows the "Make your own" look builder.
    pub show_look_builder: bool,
    /// The "Pick a look" step was shown or skipped on this computer.
    pub look_step_done: bool,
    /// Chosen output device id; None follows the system default. Changed
    /// with `output_select`, not `settings_set`.
    pub output_device: Option<String>,
    /// Home shows the grid of recent and most played shortcuts.
    pub home_shortcuts: bool,
    /// Home's top takes a colour wash from the shortcuts' artwork (only
    /// while Artwork colours is on).
    pub home_colour_wash: bool,
    /// Show completions and direct results under the search box as you type.
    pub search_suggestions: bool,
    /// Search also shows close spellings when the words as typed find little.
    pub search_typos: bool,
    /// A music link from another app pasted into Search is looked up (only
    /// the link is sent) and Search shows what it points at.
    pub music_links: bool,
    /// Remember items opened from search (shown when the empty box is focused).
    pub search_recents: bool,
    /// Media keys work while Platter is in the background.
    pub media_keys: bool,
    /// Show in the system media controls (Windows media flyout and lock
    /// screen, macOS Now Playing).
    pub media_session: bool,
    /// Closing the window hides it to the tray / menu bar.
    pub close_to_tray: bool,
    /// Start Platter when you sign in to the computer.
    pub launch_at_login: bool,
    /// New versions install by themselves: just after launch when nothing
    /// plays, otherwise when Platter quits.
    pub update_by_itself: bool,
    /// Right-click or Alt+click on the seek bar sets A-B loop points.
    pub ab_loop_handles: bool,
    /// Near a track's end the player bar shows what plays next.
    pub up_next_line: bool,
    /// Show the volume percentage while it changes.
    pub volume_percent: bool,
    /// Desktop notification on each new track (this device only).
    pub notify_track_change: bool,
    /// Ask before adding a song that's already in the playlist.
    pub playlist_ask_duplicates: bool,
    /// Name for new playlists; `#N` becomes the next free number.
    pub playlist_new_name: String,
    /// Artist info from Wikipedia and Wikidata.
    pub info_wikipedia: bool,
    /// Artist info from Last.fm (needs the user's key, kept in the keychain).
    pub info_lastfm: bool,
    /// Artist images from Fanart.tv (needs the user's key).
    pub info_fanart: bool,
    /// Artist photo and bio from TheAudioDB (needs the user's key).
    pub info_audiodb: bool,
    /// Popular songs from ListenBrainz (Last.fm top tracks when it has none
    /// and Last.fm is on).
    pub info_listenbrainz: bool,
    /// MusicBrainz: members and relationships, album dates and credits.
    pub info_musicbrainz: bool,
    /// ListenBrainz listener numbers when Last.fm has none.
    pub info_listenbrainz_stats: bool,
    /// Every name in a track's artist line links to a page, featured
    /// artists without a library entry included.
    pub link_featured: bool,
    /// Which star ratings count as liked.
    pub liked_means: LikedMeans,
    /// When track rows show the like control.
    pub like_control_rows: LikeControlRows,
    /// List Plex players in the device picker (Listen on).
    pub show_plex_players: bool,
    /// Answer as a Plex player so other Plex apps can play here (this
    /// device only; opens a local port).
    pub act_as_plex_player: bool,
    /// Moving playback to or from a player stops it on the device it leaves.
    pub move_stops_old_device: bool,
    /// Crossfade between songs (synced once settings sync arrives).
    pub crossfade: CrossfadeMode,
    /// Length of a fixed crossfade, 1 to 12 s.
    pub crossfade_seconds: u32,
    /// Songs of one album played in order never crossfade.
    pub crossfade_skip_albums: bool,
    /// Automix: DJ-style transitions where they fit.
    pub automix: bool,
    /// Where Automix plays transitions.
    pub automix_where: crate::audio::automix::Reach,
    /// Smooth (longer) or energetic (shorter, on the bar) transitions.
    pub automix_style: crate::audio::automix::Feel,
    /// Loudness leveling (synced once settings sync arrives).
    pub leveling: Leveling,
    /// How loud leveled songs play: Quiet, Normal or Loud. This device only
    /// (the car may want Loud while headphones stay Normal).
    pub loudness_level: LoudLevel,
    /// dB added to every track, -12 to +12. This device only.
    pub preamp_db: f32,
    /// Soft limiter so boosts never clip. This device only.
    pub limiter: bool,
    /// EQ on. This device only, like the rest of the EQ.
    pub eq_enabled: bool,
    /// The active curve, 31 Hz to 16 kHz, in dB.
    pub eq_bands: [f32; EQ_BANDS],
    /// The active preset id, `profile:<name>` or `custom`.
    pub eq_preset: String,
    /// Saved curves. Changed with the eq_profile commands.
    pub eq_profiles: Vec<EqProfile>,
    /// Presets or profiles bound to output devices.
    pub eq_outputs: Vec<EqOutput>,
    /// The choice for output devices without their own.
    pub eq_fallback: Option<EqChoice>,
    /// The output device the EQ last followed.
    pub eq_last_output: Option<String>,
    /// Headphone correction profiles bound to output devices (this device
    /// only). Changed with the headphone_correction commands.
    pub headphone_correction: Vec<crate::audio::hifi::DeviceCorrection>,
    /// Tune for my headphones: when headphones the correction list knows
    /// start playing, use their correction (this device only).
    pub tune_headphones: bool,
    /// Output devices whose correction was turned off by hand, so Platter
    /// never picks one there again (this device only).
    pub headphone_declined: Vec<String>,
    /// Output devices that play bit-perfect (this device only). Changed
    /// with bit_perfect_set.
    pub bit_perfect_outputs: Vec<crate::audio::hifi::BitPerfectOutput>,
    /// Share menus find public links for released music (iTunes Search and
    /// song.link). Off leaves only Platter links.
    pub share_public_links: bool,
    /// Share cards include a QR code with the Platter link.
    pub share_card_qr: bool,
    /// Share cards for released music include the song.link line.
    pub share_card_song_link: bool,
    /// List Cast devices and AirPlay receivers in the device picker
    /// (Listen on). Off keeps mDNS off.
    pub show_cast_devices: bool,
    /// Show what's playing on Discord (this device only).
    pub discord_status: bool,
    /// Show unreleased songs on Discord (off: nothing while one plays).
    pub discord_show_unreleased: bool,
    /// Unreleased songs show their cover (off: the app icon).
    pub discord_unreleased_art: bool,
    /// Pausing clears the Discord status (off: it shows as paused).
    pub discord_clear_on_pause: bool,
    /// A "Find this song" button (song.link) for released songs.
    pub discord_find_song: bool,
    /// Look up covers on Cover Art Archive (by MusicBrainz id, or a MusicBrainz
    /// search for released albums).
    pub discord_cover_archive: bool,
    /// Upload covers to Imgur with the user's client id (kept in the keychain).
    pub discord_upload_art: bool,
    /// Upload covers Cover Art Archive lacks (mostly unreleased songs) to
    /// keyless image hosts. Saved as `discordUploadCatbox` before.
    pub discord_upload_covers: bool,
    /// Which keyless hosts: automatic (in order) or one.
    pub discord_cover_host: CoverHost,
    /// What Discord's member list shows after "Listening to".
    pub discord_status_line: StatusLine,
    /// The top bar shows the Plex profile picture (this device only).
    pub show_plex_avatar: bool,
    /// Libraries included besides the connected server's main one, as
    /// `<machine id>/<section id>` (this device only; crate::libraries).
    pub libraries: Vec<String>,
    /// What the library shows when more than one server is included: "all"
    /// or one server's tag (this device only).
    pub server_view: String,
    /// Whether the lyrics view opens by itself.
    pub lyrics_mode: LyricsMode,
    /// Look lyrics up on LRCLIB when Plex has none (sends artist, title,
    /// album and length).
    pub lyrics_lrclib: bool,
    /// The user's own lyrics show ahead of Plex's for every song.
    pub lyrics_prefer_own: bool,
    /// Songs without lyrics offer "Add lyrics" in the lyrics view.
    pub lyrics_show_add: bool,
    /// Live versions keep the timing of lyrics found by artist and title
    /// (usually the studio version's). Off shows them unsynced.
    pub lyrics_live_timing: bool,
    /// The full-window view hides its controls after 3 s without movement.
    pub full_window_hide_controls: bool,
    /// Read explicit, version and edition tags from the files (this device only).
    pub read_file_tags: bool,
    /// Where this computer sees the server's music files (a mapped drive,
    /// UNC path or mounted share). Empty: not set, tags are view-only.
    pub music_folder: String,
    /// The start of Plex's file paths that stands for the music folder,
    /// found when it was picked.
    pub music_folder_server: String,
    /// Ask Plex to rescan a folder after its tags are saved.
    pub rescan_after_tag_edit: bool,
    /// Ask before saving tags to more than 50 files at once.
    pub ask_before_many_files: bool,
    /// Explicit songs play, or are left out of what plays.
    pub explicit_content: ExplicitContent,
    /// Show fan and AI edits (ARCHIVE_FLAGS).
    pub show_fan_edits: bool,
    /// Albums Plex couldn't match count as unreleased until they're tagged
    /// (off: only demo release types and archive version tags do).
    pub count_unmatched_unreleased: bool,
    /// Look albums Plex couldn't match up on MusicBrainz: a match means Plex
    /// missed it and the album is released (needs MusicBrainz on).
    pub check_unmatched_musicbrainz: bool,
    /// Ask Deezer which songs are explicit when their files don't say
    /// (sends artist and album names; crate::explicit).
    pub explicit_lookup: bool,
    /// Albums sharing ARCHIVE_GROUP show as one card with an edition picker.
    pub group_editions: bool,
    /// Edit in Plex (covers, matches, details, merge) on servers this
    /// account owns or administers.
    pub plex_edit_show: bool,
    /// Fields edited in Plex are locked so a refresh doesn't undo them.
    pub plex_edit_lock: bool,
    /// Fix match shows on unreleased albums (always with a warning).
    pub plex_edit_match_unreleased: bool,
    /// Drag songs, albums and playlists onto playlists, Liked Songs and the queue.
    pub drag_and_drop: bool,
    /// Transcribe songs without lyrics on this computer (this device only).
    pub transcribe_lyrics: bool,
    /// The speech model transcription uses (this device only). None: the
    /// default for this computer (Turbo on a graphics card, else Small).
    pub transcribe_model: Option<crate::lyrics::transcribe::model::ModelKind>,
    /// A bigger model listens after it and says what the words are, where
    /// this computer (or the Bridge) can run one. This device only.
    pub transcribe_twice: bool,
    /// Speech-model work on the graphics card when there's a usable one
    /// (this device only).
    pub transcribe_gpu: crate::lyrics::transcribe::gpu::GpuMode,
    /// How hard speech-model work may use the processor (this device only).
    pub transcribe_processor: crate::lyrics::transcribe::pace::ProcessorUse,
    /// Background speech work waits while other programs keep the processor
    /// busy or a fullscreen game is in front (this device only).
    pub transcribe_pause_busy: bool,
    /// Background speech work may use more threads while nobody is at the
    /// computer and it's on mains power (this device only).
    pub transcribe_faster_away: bool,
    /// Show lyrics transcribed on this computer.
    pub show_auto_lyrics: bool,
    /// Transcriptions travel to the user's other devices through the sync
    /// store, so each song is transcribed once.
    pub sync_transcriptions: bool,
    /// Offer to share a checked transcription to LRCLIB (asks every time).
    pub share_transcriptions: bool,
    /// ...including unreleased songs (with an extra warning).
    pub share_transcriptions_unreleased: bool,
    /// Check lyrics against the song with the speech model, when it's
    /// installed (this device only).
    pub lyrics_check_audio: bool,
    /// Move or stretch checked lyrics to the measured timing (this device only).
    pub lyrics_fix_timing: bool,
    /// Other versions (unreleased, alternate, live, version tag) take lyrics
    /// found for the released version without asking.
    pub lyrics_released_for_versions: bool,
    /// Before transcribing a song, look for official synced lyrics and
    /// check them against the song; a match is shown instead.
    pub lyrics_official_first: bool,
    /// Announce this computer to the user's other Platter devices on the
    /// network and through Plex, and let them play here (this device only).
    pub show_to_my_devices: bool,
    /// The name other devices see. Empty means the OS computer name
    /// (this device only).
    pub computer_name: String,
    /// List AirPlay receivers that need a password or pairing.
    pub show_airplay_locked: bool,
    /// Downloads: the file as it is, or an MP3 (this device only).
    pub download_quality: DownloadQuality,
    /// Downloads stop at this size, in GB (this device only).
    pub download_limit_gb: u32,
    /// Where downloads go. Empty means the app's own folder (this device
    /// only). Changed with `downloads_choose_folder`, not `settings_set`.
    pub download_folder: String,
    /// Download only over the local connection to the server (this device only).
    pub download_home_only: bool,
    /// Keep Liked Songs downloaded; new likes download too (this device only).
    pub download_liked: bool,
    /// Go offline: no network use at all, only music on this computer plays
    /// (this device only).
    pub go_offline: bool,
    /// Phone: downloads also run over mobile data (this device only).
    pub phone_mobile_downloads: bool,
    /// Phone: the last N songs played stay playable offline; 0 is off
    /// (this device only).
    pub phone_keep_recent: u32,
    /// Phone: stream quality over mobile data (this device only).
    pub phone_mobile_quality: MobileQuality,
    /// Phone: a light tap of feedback on the player's controls (this device only).
    pub phone_haptics: bool,
    /// Phone: the Home Screen and Lock Screen widgets show the song and
    /// cover; off, they show only the buttons (this device only).
    pub phone_widget_song: bool,
    /// Phone: how much the songs kept on the Apple Watch may take, in GB
    /// (one of PHONE_WATCH_ROOM_CHOICES, this device only).
    pub phone_watch_room_gb: u32,
    /// CarPlay: play on where you left off when the car connects (this device only).
    pub carplay_resume: bool,
    /// CarPlay: with no signal, lists show only what's downloaded (this device only).
    pub carplay_offline_downloads: bool,
    /// CarPlay: the playing song's words as a card in the car (this device only).
    pub carplay_words: CarWords,
    /// Telling Siri "I don't like this song" hides it as well as skipping
    /// it; off only skips (synced).
    pub siri_dislike_hides: bool,
    /// A tap or click on the cover in now playing opens the visualizer (synced).
    pub visualizer_cover_tap: bool,
    /// The visualizer's last style, remembered (synced).
    pub visualizer_style: VisualizerStyle,
    /// Sync to a device: what songs become on a device that doesn't pick
    /// its own format (synced).
    pub device_format: crate::devices::DeviceFormat,
    /// Sync to a device: Platter's own files for songs no longer chosen are
    /// removed from the device (synced).
    pub device_delete_removed: bool,
    /// Home shows the Made for you and mood and genre mix shelves.
    pub home_mixes: bool,
    /// Home's On this day shelf: what you played on this date in earlier years.
    pub home_on_this_day: bool,
    /// Home's Time travel shelf: a mix per decade and your year.
    pub home_time_travel: bool,
    /// In the Studio looks, Home leads with records: the album you were in
    /// the middle of, then shelves of albums.
    pub home_records_first: bool,
    /// How much of a mix is favourites.
    pub mix_variety: crate::mixes::Variety,
    /// Artist ids left out of mixes and radio.
    pub mix_exclude_artists: Vec<String>,
    /// Genre, style or mood names left out of mixes and radio.
    pub mix_exclude_genres: Vec<String>,
    /// Album ids left out of mixes and radio.
    pub mix_exclude_albums: Vec<String>,
    /// Unreleased music (demos and archive versions) can be in mixes.
    pub mix_unreleased: bool,
    /// Hours between daylist refreshes: 1, 3 or 6.
    pub daylist_hours: u32,
    /// When the queue ends: keep playing similar music, or stop.
    pub queue_end: QueueEnd,
    /// The shuffle button has a third state, smart shuffle.
    pub smart_shuffle: bool,
    /// "Songs that fit": library songs in a playlist's style at the end
    /// of your own playlists, each one tap to add.
    pub playlist_fits: bool,
    /// The top bar's friend activity button and panel.
    pub show_friend_activity: bool,
    /// Tell Plex what's playing now, so friends on the server see it live.
    pub share_activity: bool,
    /// The bell's dot for unseen releases on What's New.
    pub whats_new_announcements: bool,
    /// A desktop notification when a followed artist gets new music.
    pub notify_new_releases: bool,
    /// "Let others change what's playing": guests in a listening session can
    /// play, pause, skip, seek and reorder. Off, they can only add songs.
    pub listen_guests_control: bool,
    /// The listen along relay (an ntfy server); empty means ntfy.sh.
    pub listen_relay: String,
    /// "Invites expire after", hours (1, 24 or 168).
    pub listen_invite_hours: u32,
    /// The name others in a listening session see; empty means the Plex
    /// display name.
    pub listen_name: String,
    /// "Hide unreleased titles from guests": in a session you host, an
    /// unreleased song goes to guests without its title and artist.
    pub listen_hide_unreleased: bool,
    /// "Collaborative playlists": invite people to your playlists and join
    /// theirs (nothing happens without an invite).
    pub collab_playlists: bool,
    /// "Blends": playlists made from friends' tastes (nothing happens
    /// without an invite).
    pub blends: bool,
    /// "Include unreleased songs in what I share" (shared playlists and
    /// Blend taste summaries).
    pub share_unreleased: bool,
    /// Offer "Let them listen from my server" in a session you host, to
    /// someone who can't hear the song.
    pub share_offer_server: bool,
    /// "Share unreleased music": Never, Ask each time (the default) or Always.
    pub unreleased_sharing: UnreleasedSharing,
    /// "Libraries I share by default": section ids on your server, music
    /// libraries only. None chosen at first.
    pub share_default_libraries: Vec<String>,
    /// "Hide my unreleased music from people I share with": unreleased
    /// albums get a Plex label the share leaves out (needs Plex Pass).
    pub share_hide_unreleased: bool,
    /// "Allow downloads for people I share with".
    pub share_allow_downloads: bool,
    /// "Accept invites inside Platter": a friend's server invite shows here
    /// and is accepted with one click.
    pub share_accept_invites: bool,
    /// Discord shows a listening session you host.
    pub discord_listen_along: bool,
    /// Keep app-only state in a sync file in a folder (this device only).
    pub sync_enabled: bool,
    /// The folder the sync file goes in (this device only). Changed with
    /// `sync_file_choose_folder` / `sync_file_use_folder`, not `settings_set`.
    pub sync_folder: String,
    /// What to sync: settings marked Synced (this device only).
    pub sync_settings: bool,
    /// What to sync: library folders and pins (this device only).
    pub sync_library: bool,
    /// What to sync: followed artists and hidden items (this device only).
    pub sync_follows: bool,
    /// What to sync: lyrics you wrote (this device only).
    pub sync_lyrics: bool,
    /// What to sync: saved looks and themes (this device only).
    pub sync_looks: bool,
    /// What to sync: what each device downloaded, offered to the others
    /// with one tap (this device only). Nothing downloads by itself.
    pub sync_downloads: bool,
    /// What to sync: plays brought in from elsewhere, between paired
    /// devices (this device only).
    pub sync_plays: bool,
    /// Keep my devices in sync: paired devices swap changes directly, at
    /// home or away (this device only). On by default; does nothing until
    /// a device is paired.
    pub device_sync: bool,
    /// Sync when I'm away from home: paired devices not on this network
    /// swap changes through the sealed relay (this device only).
    pub device_sync_away: bool,
    /// Send big things (a first copy, imported plays) only on Wi-Fi, not
    /// on mobile data (this device only).
    pub device_sync_wifi_only: bool,
    /// Let my other devices use Lidarr through this computer: the user's
    /// own paired devices (same account, checked) reach Lidarr through this
    /// one over their device link, and the key stays here (this device
    /// only). On by default; does nothing until Lidarr is set up here.
    pub home_side_lidarr: bool,
    /// Platter Bridge, Lyrics for every song: a paired Bridge transcribes
    /// songs without lyrics at night and every device gets them; computers
    /// then leave their background batch to it (synced).
    pub bridge_lyrics: bool,
    /// When the Bridge transcribes, in this computer's time zone (synced).
    pub bridge_lyrics_hours: crate::homeside::wire::NightHours,
    /// Platter Bridge, Lidarr from anywhere: the Bridge does Lidarr work
    /// and answers Lidarr for devices away from home (synced).
    pub bridge_lidarr: bool,
    /// Bookmarks has a row in the library.
    pub bookmarks_in_library: bool,
    /// The Stats page (profile menu and library row).
    pub stats_page: bool,
    /// The stats strip on song, artist and album pages.
    pub stats_strip: bool,
    /// Monthly recaps on the Stats page (saved as `monthlyStatsOnProfile` by earlier builds).
    pub monthly_stats: bool,
    /// Compare stats with friends (a summary only, never the history).
    pub stats_compare: bool,
    /// Wrapped and the yearly Top Songs lists.
    pub wrapped_top_songs: bool,
    /// "N plays" under titles on yearly Top Songs lists.
    pub top_songs_show_plays: bool,
    /// Song lineage: "Lineage" in song menus, the versions panel and Your stats.
    pub show_lineage: bool,
    /// "Describe a playlist" in the create menu and the smart playlist editor.
    pub show_describe_playlist: bool,
    /// The sound map page and its entries (shown once songs are analysed).
    pub show_sound_map: bool,
    /// Names Plex matched to one MusicBrainz artist count as one in stats.
    pub artist_aliases_auto: bool,
    /// Compare plays both versions at matched loudness when the server has it.
    pub compare_level_match: bool,
    /// Scrobble to Last.fm (once signed in).
    pub scrobble_lastfm: bool,
    /// Scrobble to ListenBrainz (with the user token).
    pub scrobble_listenbrainz: bool,
    /// Unreleased music scrobbles too.
    pub scrobble_unreleased: bool,
    /// The AI provider for prompted playlists (none by default).
    pub ai_provider: crate::smart::prompt::AiProvider,
    /// The provider's model.
    pub ai_model: String,
    /// Lidarr's address (empty: Lidarr isn't set up). Its API key is in the
    /// keychain.
    pub lidarr_url: String,
    /// Lidarr's away address (a reverse proxy, tunnel or VPN), tried when the
    /// home one doesn't answer. Empty: none.
    pub lidarr_away_url: String,
    /// The artist page lists official releases the library lacks (with
    /// Request) when Lidarr is set up and its check passed.
    pub show_missing_releases: bool,
    /// Lidarr's staging folder for upgrades, as Lidarr sees it: one of its
    /// root folders that Plex does not scan. Empty: upgrades are off.
    pub lidarr_staging_folder: String,
    /// Upgrades ask before each swap (off swaps on their own, under the
    /// same rules).
    pub upgrades_ask: bool,
    /// Better copies of albums already in the library are looked for and
    /// swapped in by themselves (released albums only, never one holding
    /// an unreleased file).
    pub better_copies: bool,
    /// What better copies aim for.
    pub better_copies_aim: crate::lidarr::modes::Target,
    /// Ask Plex to scan just the new folder when a Managed album Lidarr
    /// imported doesn't show up in Plex within about two minutes.
    pub lidarr_scan_after_import: bool,
    /// After adding a protected album to the library (and unmonitoring it
    /// in Lidarr), free its copy in the staging folder.
    pub lidarr_free_staging: bool,
    /// Practice mode runs until this time (unix seconds): Platter logs what
    /// it would have added or swapped without doing it. -1: the first week
    /// after setup (kept in the shared Lidarr state); 0: off.
    pub lidarr_practice_until: i64,
    /// A provenance note starting with this marks an official source
    /// (upgrades without ISRCs need it).
    pub upgrade_official_prefix: String,
    /// The miniplayer window stays above other windows (this device only).
    pub miniplayer_on_top: bool,
    /// The miniplayer's card takes a colour from the cover (this device only).
    pub miniplayer_tint: bool,
    /// The miniplayer lists what's up next when it's tall enough (this device only).
    pub miniplayer_queue: bool,
    /// A wide miniplayer puts the title and queue beside the art (this device only).
    pub miniplayer_side_by_side: bool,
    /// Where the miniplayer was last, in logical pixels. Kept by the core,
    /// read only here.
    pub miniplayer_bounds: Option<crate::platform::miniplayer::WindowBounds>,
    /// Keyboard power mode: jump hints, j / k, g g, G and / (main window).
    pub power_keys: bool,
    /// The key that shows the jump hints.
    pub hint_key: HintKey,
    /// Serve what's playing on 127.0.0.1 for widgets (this device only).
    pub now_playing_feed: bool,
    /// The feed's port (this device only).
    pub now_playing_feed_port: u16,
    /// Let a paired Stream Deck see what's playing and control it, on
    /// 127.0.0.1 (this device only).
    pub allow_stream_deck: bool,
    /// Library import sources turned on (ids from `import::sources`).
    pub import_sources: Vec<String>,
    /// Look for changes in the connected account every hour while the app
    /// runs.
    pub streaming_recheck: bool,
    /// Connected account: liked songs come over.
    pub streaming_liked: bool,
    /// Connected account: playlists come over.
    pub streaming_playlists: bool,
    /// Connected account: saved albums join the albums to get.
    pub streaming_albums: bool,
    /// Connected account: followed artists are followed here.
    pub streaming_follows: bool,
    /// Connected account: songs taken off a list there are taken off here.
    pub streaming_remove: bool,
    /// The Missing page lists songs and albums from imported listening
    /// history that aren't in the library ("Played a lot").
    pub show_played_a_lot: bool,
    /// Fewest plays a song or album needs to be on that list.
    pub played_min_plays: u32,
    /// Which plays that list counts: `all`, `year` or `days90`.
    pub played_period: String,
    /// Artists played almost only late at night (sleep and background
    /// music) are left out of that list and of Bring in my listening.
    pub played_skip_sleep: bool,
    /// "Bring in my listening": request albums from "Played a lot" in
    /// waves through Lidarr, a few a day.
    pub bring_in: bool,
    /// The waves' fewest plays, highest first.
    pub bring_in_waves: Vec<u32>,
    /// Most albums it asks for in a day.
    pub bring_in_per_day: u32,
    /// Pause while the music share has less free space than this (GB).
    pub bring_in_min_free_gb: u32,
    /// Pause while Lidarr's queue holds more than this.
    pub bring_in_max_queue: u32,
    /// Bringing music over: like a liked song when its album arrives.
    pub bring_like_arrivals: bool,
    /// Bringing music over: add a playlist's missing songs as their albums arrive.
    pub bring_fill_playlists: bool,
    /// Bringing music over: once Get was pressed, albums later reads find
    /// missing are got by themselves.
    pub bring_get_new: bool,
    /// Folder names on a song's path that hint it's unreleased. They only
    /// add weight to "Why?", never decide on their own.
    pub archive_folder_keywords: Vec<String>,
    /// The tag a file's release status is read from: empty for Auto
    /// (ARCHIVE_VERSION, STATUS, RELEASESTATUS, RELEASETYPE), else a tag
    /// name. ARCHIVE_VERSION always comes first.
    pub release_status_tag: String,
    /// Custom release status values and what they mean, checked before the
    /// built-in ones.
    pub release_status_values: Vec<crate::tags::provenance::ValueMap>,
    /// Era cards (ARCHIVE_ERA) on artist pages.
    pub show_era_cards: bool,
    /// "+N versions" on song rows that have other versions.
    pub show_version_counts: bool,
    /// The library doctor checks the library in the background.
    pub library_doctor: bool,
    /// Which of its checks run.
    pub doctor_checks: crate::doctor::Checks,
    /// Album covers smaller than this (longest side, pixels) count as small.
    pub doctor_cover_px: u32,
    /// Release radar: new releases from followed and most played artists
    /// (MusicBrainz, about once a day), on Home and its own page.
    pub release_radar: bool,
    /// A notification when the radar finds new releases.
    pub radar_notify: bool,
    /// New albums from followed artists are got through Lidarr (off just
    /// shows them on the radar).
    pub follow_get: bool,
    /// Singles from followed artists are got too, not only albums and EPs.
    /// Saved under a new name (the old `followGetSingles` was off by
    /// default), so it starts on for everyone once.
    pub follow_singles: bool,
    /// Releases out in the two months before a follow (or since it, while
    /// nothing could be got) are got too, not only what comes out after.
    pub follow_recent: bool,
    /// Most new albums got a day for followed artists.
    pub auto_request_cap: u32,
    /// An older build's "Auto-request new albums" switch, kept until its
    /// artists have become followed ones (off: they just show).
    #[serde(rename = "autoRequest", skip_serializing_if = "Option::is_none")]
    pub legacy_auto_request: Option<bool>,
    /// Fingerprint songs on this computer and look them up on AcoustID
    /// (only the fingerprint and length are sent). This device only.
    pub identify_by_sound: bool,
    /// Which songs: untagged only, or all (this device).
    pub sound_id_scope: crate::soundid::Scope,
    /// Minutes between checks of a Subsonic server for library changes
    /// (this device only).
    pub subsonic_check_minutes: u32,
    /// Keep the queue on servers that hold one, so another app can pick it
    /// up there.
    pub save_queue_on_server: bool,
    /// Search also shows artists, albums and songs from MusicBrainz that
    /// aren't in the library.
    pub catalogue_search: bool,
    /// "Fans also like" on artist pages includes artists not in the library.
    pub fans_also_like_catalogue: bool,
    /// The "New to you" shelf on Home: artists like the ones played most.
    pub home_new_to_you: bool,
    /// Artists the user said "Not interested" to (never suggested again).
    pub dismissed_artists: Vec<crate::discover::Dismissed>,
    /// Where search finds music the library lacks: `lidarr` (Lidarr's own
    /// search when it's set up, else MusicBrainz) or `musicbrainz`.
    pub catalogue_source: String,
    /// Get shows the request dialog every time instead of sending at once.
    pub ask_before_get: bool,
    /// Tapping a song the library doesn't have gets it through Lidarr and
    /// plays it as soon as it's here.
    pub lidarr_tap_to_get: bool,
    /// A tapped song's release is the fastest good one (usenet first, well
    /// seeded torrents next) rather than Lidarr's own first choice.
    pub lidarr_prefer_fastest: bool,
    /// A download Platter asked for that Lidarr couldn't import is taken
    /// out of the queue, that copy blocklisted, and another searched for.
    pub lidarr_clear_failed: bool,
    /// A tapped song plays from the finished download, before Lidarr moves
    /// it into the library, when this device can open the file.
    pub lidarr_play_arriving: bool,
    /// People the server is shared with may request music the server
    /// doesn't have (the owner says yes, or it goes straight through).
    pub requests_from_others: bool,
    /// What each person may do, by Plex user id: `off`, `ask` (the
    /// default for anyone not listed) or `straight`.
    pub request_rules: Vec<RequestRule>,
    /// Albums a week a Straight away person gets without a yes.
    pub request_weekly_limit: u32,
    /// A second request from the same person within a few minutes doesn't
    /// notify again.
    pub request_group_notices: bool,
    /// The kinds "Get albums" offers ticked: `studio`, `ep`, `live`, `compilation`.
    pub get_albums_kinds: Vec<String>,
    /// The discography chip an artist page opens on (the last one picked):
    /// `popular`, `albums`, `singlesEps`, `compilations`...
    pub discography_chip: String,
    /// The full discography's order (`date` newest first, or `name` A to Z),
    /// whether it's reversed, and its view (`list` or `grid`).
    pub discography_sort: String,
    pub discography_reverse: bool,
    pub discography_view: String,
    /// Badges, the On the shelf filter and the Stats shelf for albums the
    /// user owns on vinyl, CD, cassette or another format.
    pub show_physical_collection: bool,
    /// "Missing from the shelf": albums played most that aren't owned.
    pub shelf_missing_list: bool,
    /// A Sleeve notes tab on album pages and Credits in song menus.
    pub show_sleeve_notes: bool,
    /// Sleeve notes look credits up on MusicBrainz (and Discogs with a token).
    pub sleeve_lookups: bool,
    /// Album tracklists show a record's sides (from a vinyl edition, or split by hand).
    pub show_vinyl_sides: bool,
    /// The record player pauses at the end of a side until Flip.
    pub flip_pause: bool,
    /// A Crates page: the library by label, producer, studio, era and genre.
    pub show_crates: bool,
    /// Album pages show "More from <label>" and other crate shelves.
    pub crate_shelves: bool,
    /// Keep a listening diary (albums played start to finish, rated and noted).
    pub keep_diary: bool,
    /// Albums played start to finish go in the diary on their own.
    pub diary_auto: bool,
    /// The diary travels in the sync file (this device; off: it stays here).
    pub sync_diary: bool,
    /// List DLNA / UPnP renderers under Listen on (SSDP searches only while on).
    pub show_dlna_devices: bool,
    /// platter:// command links, scripts and the command line can control playback (through the local control API).
    pub allow_automation: bool,
    /// The language lyrics are translated into.
    pub translate_to: String,
    /// Where lyrics translations come from (a LibreTranslate-compatible address); empty: no translation.
    pub translation_service: String,
    /// A romanised line under Japanese, Korean, Chinese, Hindi and Cyrillic lyrics.
    pub show_pronunciation: bool,
    /// Pins sit at the top of the library sidebar.
    pub pins_in_library: bool,
    /// Shelf view in Your Library: a spine is wider the more songs the album
    /// has (this device only).
    pub spine_width_by_tracks: bool,
    /// Stats, mixes and recaps include the signed-in user's play history from
    /// their Plex server (playhistory::).
    pub include_plex_history: bool,
    /// The same for Tautulli's history, once Tautulli is set up.
    pub include_tautulli_history: bool,
    /// The same for Last.fm scrobbles, once Last.fm is connected.
    pub include_lastfm_history: bool,
    /// Tautulli's address (empty: Tautulli isn't set up). Its API key is in
    /// the keychain.
    pub tautulli_url: String,
    /// Offer a setup guide when a feature that has one is first used.
    pub show_setup_guides: bool,
    /// Show the "?" buttons that open help next to complex screens.
    pub show_help_buttons: bool,
}

/// Minutes between Subsonic change checks the setting offers.
pub const SUBSONIC_CHECK_CHOICES: [u32; 5] = [1, 5, 15, 30, 60];

/// Most folder keywords kept, and the longest one.
pub const FOLDER_KEYWORDS_MAX: usize = 20;
pub const FOLDER_KEYWORD_LEN_MAX: usize = 40;

/// Longest custom release status tag name, most custom values, and the
/// longest value.
pub const STATUS_TAG_LEN_MAX: usize = 64;
pub const STATUS_VALUES_MAX: usize = 50;
pub const STATUS_VALUE_LEN_MAX: usize = 60;

/// Longest model name accepted.
pub const AI_MODEL_MAX: usize = 100;

/// Longest staging folder path accepted.
pub const STAGING_FOLDER_MAX: usize = 400;

/// Lidarr's staging folder as stored: a full folder path as Lidarr sees it
/// (`/downloads/upgrades`, `D:\Upgrades`, `\\nas\upgrades`), with no
/// trailing separator; blank clears it.
pub fn staging_folder(f: &str) -> AppResult<String> {
    let f = f.trim();
    let f = if f.len() > 1 { f.trim_end_matches(['/', '\\']) } else { f };
    if f.is_empty() {
        return Ok(String::new());
    }
    let bad = || AppError::Invalid("Write the folder's full path as Lidarr sees it, like /downloads/upgrades.".into());
    let b = f.as_bytes();
    let absolute = f.starts_with('/') || f.starts_with("\\\\") || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'));
    let ok = absolute && f.len() <= STAGING_FOLDER_MAX && !f.chars().any(char::is_control) && f.split(['/', '\\']).all(|p| p != "..");
    if ok && f.split(['/', '\\']).any(|p| !p.is_empty() && !p.ends_with(':')) { Ok(f.to_string()) } else { Err(bad()) }
}

/// Lidarr's address as stored: an http(s) address with no query, sign-in or
/// trailing slash; blank clears it.
pub fn lidarr_url(u: &str) -> AppResult<String> {
    let u = u.trim().trim_end_matches('/');
    if u.is_empty() {
        return Ok(String::new());
    }
    let bad = || AppError::Invalid("Lidarr's address is a web address like http://192.168.x.x:8686.".into());
    let parsed = url::Url::parse(u).map_err(|_| bad())?;
    let ok = matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && u.len() <= 300;
    if ok { Ok(u.to_string()) } else { Err(bad()) }
}

/// Tautulli's address as stored, checked like Lidarr's; blank clears it.
pub fn tautulli_url(u: &str) -> AppResult<String> {
    lidarr_url(u).map_err(|_| AppError::Invalid("Tautulli's address is a web address like http://192.168.x.x:8181.".into()))
}

/// A discography chip: Popular releases, a release section, or one of the
/// user's own sections (`custom:<name>`).
fn discography_chip(c: &str) -> AppResult<String> {
    const CHIPS: [&str; 10] = ["popular", "albums", "singlesEps", "live", "compilations", "soundtracks", "remixes", "demos", "mixtapes", "unreleased"];
    let custom = c.strip_prefix("custom:").is_some_and(|n| !n.trim().is_empty() && n.chars().count() <= 200);
    if CHIPS.contains(&c) || custom { Ok(c.to_string()) } else { Err(AppError::Invalid("Pick one of the release types.".into())) }
}

/// Safe defaults: anything that sends data off this computer, writes to the
/// server or opens a network port starts off, and Settings or a setup guide
/// turns it on (`risky_features_start_off` checks the list). Kept on on
/// purpose: reporting plays to your own Plex server (it's what a Plex player
/// does; Private session stops it), looking for speakers on your own network
/// (nothing about you is sent), offers that ask before each send, and
/// answering Lidarr for your own paired devices (homeSideLidarr: only your
/// own devices, checked, and nothing goes to anyone else).
impl Default for Settings {
    fn default() -> Self {
        Self {
            private_session: false,
            report_plays: true,
            volume: 0.7,
            shuffle_style: ShuffleStyle::Spread,
            quality_home: StreamQuality::Original,
            quality_away: StreamQuality::Kbps320,
            ease_on_weak_signal: true,
            show_format_badge: true,
            signal_path_badge: true,
            resume_contexts: true,
            precache_count: 5,
            popular_source: PopularSource::Global,
            art_cache_mb: 2048,
            artwork_colours: true,
            reduce_motion: ReduceMotion::System,
            theme: ThemeMode::Studio,
            accent: "brass".into(),
            follow_system: true,
            new_look_offered: true,
            record_motion: RecordMotion::Full,
            tonearm_seek: true,
            readout_face: true,
            cover_light: CoverLight::On,
            theme_file: None,
            layout: crate::themes::Layout::index(),
            layout_offered: true,
            turntable_column: ColumnSize::Medium,
            console_columns: CONSOLE_DEFAULT_COLUMNS.iter().map(|c| c.to_string()).collect(),
            console_sort: String::new(),
            console_tree: CONSOLE_TREE_DEFAULT,
            console_details: CONSOLE_DETAILS_DEFAULT,
            show_look_builder: true,
            look_step_done: false,
            output_device: None,
            home_shortcuts: true,
            home_colour_wash: true,
            search_suggestions: true,
            search_typos: true,
            music_links: true,
            search_recents: true,
            media_keys: true,
            media_session: true,
            close_to_tray: false,
            launch_at_login: false,
            update_by_itself: true,
            ab_loop_handles: true,
            up_next_line: true,
            volume_percent: true,
            notify_track_change: false,
            playlist_ask_duplicates: true,
            playlist_new_name: crate::db::playlists::DEFAULT_NAME.to_string(),
            info_wikipedia: false,
            info_lastfm: false,
            info_fanart: false,
            info_audiodb: false,
            info_listenbrainz: false,
            info_musicbrainz: false,
            info_listenbrainz_stats: false,
            link_featured: true,
            liked_means: LikedMeans::Five,
            like_control_rows: LikeControlRows::Hover,
            show_plex_players: true,
            act_as_plex_player: false,
            move_stops_old_device: true,
            crossfade: CrossfadeMode::Smart,
            crossfade_seconds: 6,
            crossfade_skip_albums: true,
            automix: true,
            automix_where: crate::audio::automix::Reach::PlaylistsAndMixes,
            automix_style: crate::audio::automix::Feel::Smooth,
            leveling: Leveling::Smart,
            loudness_level: LoudLevel::Normal,
            preamp_db: 0.0,
            limiter: true,
            eq_enabled: false,
            eq_bands: [0.0; EQ_BANDS],
            eq_preset: "flat".into(),
            eq_profiles: Vec::new(),
            eq_outputs: Vec::new(),
            eq_fallback: None,
            eq_last_output: None,
            headphone_correction: Vec::new(),
            tune_headphones: true,
            headphone_declined: Vec::new(),
            bit_perfect_outputs: Vec::new(),
            share_public_links: false,
            share_card_qr: true,
            share_card_song_link: true,
            show_cast_devices: true,
            discord_status: false,
            discord_show_unreleased: true,
            discord_unreleased_art: true,
            discord_clear_on_pause: true,
            discord_find_song: true,
            discord_cover_archive: true,
            discord_upload_art: false,
            discord_upload_covers: false,
            discord_cover_host: CoverHost::Auto,
            discord_status_line: StatusLine::App,
            show_plex_avatar: true,
            libraries: Vec::new(),
            server_view: "all".into(),
            lyrics_mode: LyricsMode::AutoShow,
            lyrics_lrclib: true,
            lyrics_prefer_own: false,
            lyrics_show_add: true,
            lyrics_live_timing: false,
            full_window_hide_controls: true,
            read_file_tags: true,
            music_folder: String::new(),
            music_folder_server: String::new(),
            rescan_after_tag_edit: true,
            ask_before_many_files: true,
            explicit_content: ExplicitContent::Allowed,
            show_fan_edits: false,
            count_unmatched_unreleased: true,
            check_unmatched_musicbrainz: false,
            explicit_lookup: true,
            group_editions: true,
            plex_edit_show: true,
            plex_edit_lock: true,
            plex_edit_match_unreleased: true,
            drag_and_drop: true,
            transcribe_lyrics: !cfg!(mobile),
            transcribe_model: None,
            transcribe_twice: true,
            transcribe_gpu: Default::default(),
            transcribe_processor: Default::default(),
            transcribe_pause_busy: true,
            transcribe_faster_away: true,
            show_auto_lyrics: true,
            sync_transcriptions: true,
            share_transcriptions: true,
            share_transcriptions_unreleased: false,
            lyrics_check_audio: true,
            lyrics_fix_timing: true,
            lyrics_released_for_versions: false,
            lyrics_official_first: true,
            // A phone is useless to hand off to if nothing can see it.
            show_to_my_devices: cfg!(mobile),
            computer_name: String::new(),
            show_airplay_locked: false,
            download_quality: DownloadQuality::Original,
            download_limit_gb: 20,
            download_folder: String::new(),
            download_home_only: true,
            download_liked: false,
            go_offline: false,
            phone_mobile_downloads: false,
            phone_keep_recent: 50,
            phone_mobile_quality: MobileQuality::Auto,
            phone_haptics: true,
            phone_widget_song: true,
            phone_watch_room_gb: 2,
            carplay_resume: true,
            carplay_offline_downloads: true,
            carplay_words: CarWords::Car,
            siri_dislike_hides: true,
            visualizer_cover_tap: true,
            visualizer_style: VisualizerStyle::Grooves,
            device_format: crate::devices::DeviceFormat::Original,
            device_delete_removed: false,
            home_mixes: true,
            home_on_this_day: true,
            home_time_travel: true,
            home_records_first: true,
            mix_variety: crate::mixes::Variety::Balanced,
            mix_exclude_artists: Vec::new(),
            mix_exclude_genres: Vec::new(),
            mix_exclude_albums: Vec::new(),
            mix_unreleased: true,
            daylist_hours: 3,
            queue_end: QueueEnd::KeepPlaying,
            smart_shuffle: true,
            playlist_fits: true,
            show_friend_activity: true,
            share_activity: false,
            whats_new_announcements: true,
            notify_new_releases: false,
            listen_guests_control: true,
            listen_relay: String::new(),
            listen_invite_hours: 24,
            listen_name: String::new(),
            listen_hide_unreleased: false,
            collab_playlists: true,
            blends: true,
            share_unreleased: false,
            share_offer_server: true,
            unreleased_sharing: UnreleasedSharing::Ask,
            share_default_libraries: Vec::new(),
            share_hide_unreleased: true,
            share_allow_downloads: false,
            share_accept_invites: true,
            discord_listen_along: true,
            sync_enabled: false,
            sync_folder: String::new(),
            sync_settings: true,
            sync_library: true,
            sync_follows: true,
            sync_lyrics: true,
            sync_looks: true,
            sync_downloads: true,
            sync_plays: true,
            device_sync: true,
            device_sync_away: true,
            device_sync_wifi_only: true,
            home_side_lidarr: true,
            bridge_lyrics: true,
            bridge_lyrics_hours: Default::default(),
            bridge_lidarr: true,
            bookmarks_in_library: true,
            stats_page: true,
            stats_strip: true,
            monthly_stats: true,
            stats_compare: false,
            wrapped_top_songs: true,
            top_songs_show_plays: false,
            show_lineage: true,
            show_describe_playlist: true,
            show_sound_map: true,
            artist_aliases_auto: true,
            compare_level_match: true,
            scrobble_lastfm: false,
            scrobble_listenbrainz: false,
            scrobble_unreleased: false,
            ai_provider: crate::smart::prompt::AiProvider::None,
            ai_model: crate::smart::prompt::DEFAULT_MODEL.to_string(),
            lidarr_url: String::new(),
            lidarr_away_url: String::new(),
            show_missing_releases: true,
            lidarr_staging_folder: String::new(),
            upgrades_ask: false,
            better_copies: true,
            better_copies_aim: crate::lidarr::modes::Target::Lossless,
            lidarr_scan_after_import: true,
            lidarr_free_staging: true,
            lidarr_practice_until: -1,
            upgrade_official_prefix: "Official".into(),
            miniplayer_on_top: true,
            miniplayer_tint: true,
            miniplayer_queue: false,
            miniplayer_side_by_side: true,
            miniplayer_bounds: None,
            power_keys: false,
            hint_key: HintKey::F,
            now_playing_feed: false,
            now_playing_feed_port: crate::feed::DEFAULT_PORT,
            allow_stream_deck: false,
            import_sources: Vec::new(),
            streaming_recheck: true,
            streaming_liked: true,
            streaming_playlists: true,
            streaming_albums: true,
            streaming_follows: true,
            streaming_remove: true,
            show_played_a_lot: true,
            played_min_plays: crate::import::played::MIN_PLAYS_DEFAULT,
            played_period: "all".into(),
            played_skip_sleep: true,
            bring_in: false,
            bring_in_waves: crate::lidarr::waves::DEFAULT_WAVES.to_vec(),
            bring_in_per_day: crate::lidarr::waves::DEFAULT_PER_DAY,
            bring_in_min_free_gb: crate::lidarr::waves::DEFAULT_MIN_FREE_GB,
            bring_in_max_queue: crate::lidarr::waves::DEFAULT_MAX_QUEUE,
            bring_like_arrivals: true,
            bring_fill_playlists: true,
            bring_get_new: true,
            archive_folder_keywords: crate::db::release::default_folder_keywords(),
            release_status_tag: String::new(),
            release_status_values: Vec::new(),
            show_era_cards: true,
            show_version_counts: true,
            library_doctor: true,
            doctor_checks: crate::doctor::Checks::default(),
            doctor_cover_px: crate::doctor::DEFAULT_COVER_PX,
            release_radar: false,
            radar_notify: true,
            follow_get: true,
            follow_singles: true,
            follow_recent: true,
            auto_request_cap: crate::radar::DEFAULT_CAP,
            legacy_auto_request: None,
            identify_by_sound: false,
            sound_id_scope: crate::soundid::Scope::Untagged,
            subsonic_check_minutes: crate::subsonic::manager::DEFAULT_POLL_MINUTES,
            save_queue_on_server: false,
            // On by default (Adam, 2026-10-17): search finds music you don't
            // have. What you type goes to your Lidarr, or MusicBrainz without
            // it (PRIVACY.md says so); Settings > Search turns it off.
            catalogue_search: true,
            fans_also_like_catalogue: false,
            home_new_to_you: false,
            dismissed_artists: Vec::new(),
            catalogue_source: "lidarr".into(),
            ask_before_get: false,
            lidarr_tap_to_get: true,
            lidarr_prefer_fastest: true,
            lidarr_clear_failed: true,
            lidarr_play_arriving: true,
            requests_from_others: true,
            request_rules: Vec::new(),
            request_weekly_limit: 20,
            request_group_notices: true,
            get_albums_kinds: crate::discover::DEFAULT_GET_KINDS.iter().map(|k| k.to_string()).collect(),
            discography_chip: "popular".into(),
            discography_sort: "date".into(),
            discography_reverse: false,
            discography_view: "list".into(),
            show_physical_collection: true,
            shelf_missing_list: false,
            show_sleeve_notes: true,
            sleeve_lookups: true,
            show_vinyl_sides: true,
            flip_pause: false,
            show_crates: true,
            crate_shelves: true,
            keep_diary: true,
            diary_auto: true,
            sync_diary: false,
            show_dlna_devices: true,
            allow_automation: false,
            translate_to: "en".into(),
            translation_service: String::new(),
            show_pronunciation: false,
            pins_in_library: true,
            spine_width_by_tracks: true,
            include_plex_history: true,
            include_tautulli_history: true,
            include_lastfm_history: true,
            tautulli_url: String::new(),
            show_setup_guides: true,
            show_help_buttons: true,
        }
    }
}

/// Settings that travel in the sync file and between paired devices
/// (camelCase names, as on the wire). Everything else is this device only.
/// Every setting is in exactly one of this list, [`DEVICE_SETTINGS`] and
/// [`FORM_FACTOR_ONLY`] (a test checks).
/// What one person the server is shared with may do with requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RequestRule {
    /// Their Plex user id.
    pub user_id: String,
    pub rule: crate::asks::Rule,
}

/// The weekly limits offered for Straight away.
pub const REQUEST_LIMIT_CHOICES: &[u32] = &[5, 10, 20, 50];

/// One rule per person, real ids only, and nobody listed with the default.
pub fn tidy_request_rules(list: &[RequestRule]) -> Vec<RequestRule> {
    let mut out: Vec<RequestRule> = Vec::new();
    for r in list.iter().rev() {
        let id = r.user_id.trim();
        if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) || out.iter().any(|o| o.user_id == id) {
            continue;
        }
        out.push(RequestRule { user_id: id.to_string(), rule: r.rule });
    }
    out.retain(|r| r.rule != crate::asks::Rule::Ask);
    out.reverse();
    out
}

pub const SYNCED_SETTINGS: &[&str] = &[
    // Platter Bridge: its work is for every device.
    "bridgeLyrics",
    "bridgeLyricsHours",
    "bridgeLidarr",
    "reportPlays",
    "shuffleStyle",
    "qualityHome",
    "qualityAway",
    "easeOnWeakSignal",
    "showFormatBadge",
    "signalPathBadge",
    "visualizerCoverTap",
    "siriDislikeHides",
    "visualizerStyle",
    "resumeContexts",
    "popularSource",
    "deviceFormat",
    "deviceDeleteRemoved",
    "artworkColours",
    "reduceMotion",
    "theme",
    "accent",
    "followSystem",
    "recordMotion",
    "tonearmSeek",
    "readoutFace",
    "coverLight",
    "themeFile",
    "showLookBuilder",
    "homeColourWash",
    "searchSuggestions",
    "searchTypos",
    "musicLinks",
    "abLoopHandles",
    "upNextLine",
    "volumePercent",
    "playlistAskDuplicates",
    "playlistFits",
    "playlistNewName",
    "infoWikipedia",
    "infoLastfm",
    "infoFanart",
    "infoAudiodb",
    "infoListenbrainz",
    "infoMusicbrainz",
    "infoListenbrainzStats",
    "linkFeatured",
    "likedMeans",
    "likeControlRows",
    "showPlexPlayers",
    "moveStopsOldDevice",
    "crossfade",
    "crossfadeSeconds",
    "crossfadeSkipAlbums",
    "automix",
    "automixWhere",
    "automixStyle",
    "leveling",
    "sharePublicLinks",
    "shareCardQr",
    "shareCardSongLink",
    "showCastDevices",
    "lyricsMode",
    "lyricsLrclib",
    "lyricsPreferOwn",
    "lyricsShowAdd",
    "lyricsLiveTiming",
    "lyricsReleasedForVersions",
    "lyricsOfficialFirst",
    "fullWindowHideControls",
    "explicitContent",
    "showFanEdits",
    "countUnmatchedUnreleased",
    "checkUnmatchedMusicbrainz",
    "explicitLookup",
    "groupEditions",
    "plexEditShow",
    "plexEditLock",
    "plexEditMatchUnreleased",
    "dragAndDrop",
    "showAutoLyrics",
    "syncTranscriptions",
    "shareTranscriptions",
    "shareTranscriptionsUnreleased",
    "homeMixes",
    "homeOnThisDay",
    "homeTimeTravel",
    "homeRecordsFirst",
    "mixVariety",
    "mixExcludeArtists",
    "mixExcludeGenres",
    "mixExcludeAlbums",
    "mixUnreleased",
    "daylistHours",
    "queueEnd",
    "smartShuffle",
    "showFriendActivity",
    "shareActivity",
    "whatsNewAnnouncements",
    "listenGuestsControl",
    "listenInviteHours",
    "listenName",
    "listenHideUnreleased",
    "collabPlaylists",
    "blends",
    "shareUnreleased",
    "shareOfferServer",
    "unreleasedSharing",
    "shareDefaultLibraries",
    "shareHideUnreleased",
    "shareAllowDownloads",
    "shareAcceptInvites",
    "bookmarksInLibrary",
    "statsPage",
    "statsStrip",
    "monthlyStats",
    "statsCompare",
    "wrappedTopSongs",
    "topSongsShowPlays",
    "showLineage",
    "showDescribePlaylist",
    "showSoundMap",
    "artistAliasesAuto",
    "compareLevelMatch",
    "scrobbleUnreleased",
    "aiModel",
    "lidarrUrl",
    "lidarrAwayUrl",
    "showMissingReleases",
    "lidarrStagingFolder",
    "upgradesAsk",
    "betterCopies",
    "betterCopiesAim",
    "lidarrScanAfterImport",
    "lidarrFreeStaging",
    "lidarrPracticeUntil",
    "upgradeOfficialPrefix",
    "powerKeys",
    "hintKey",
    "importSources",
    "streamingRecheck",
    "streamingLiked",
    "streamingPlaylists",
    "streamingAlbums",
    "streamingFollows",
    "streamingRemove",
    "showPlayedALot",
    "playedMinPlays",
    "playedPeriod",
    "playedSkipSleep",
    "bringIn",
    "bringInWaves",
    "bringInPerDay",
    "bringInMinFreeGb",
    "bringInMaxQueue",
    "bringLikeArrivals",
    "bringFillPlaylists",
    "bringGetNew",
    "archiveFolderKeywords",
    "releaseStatusTag",
    "releaseStatusValues",
    "rescanAfterTagEdit",
    "askBeforeManyFiles",
    "showEraCards",
    "showVersionCounts",
    "libraryDoctor",
    "doctorChecks",
    "doctorCoverPx",
    "releaseRadar",
    "radarNotify",
    "followGet",
    "followSingles",
    "followRecent",
    "autoRequestCap",
    "saveQueueOnServer",
    "catalogueSearch",
    "fansAlsoLikeCatalogue",
    "homeNewToYou",
    "dismissedArtists",
    "catalogueSource",
    "askBeforeGet",
    "lidarrTapToGet",
    "lidarrPreferFastest",
    "lidarrClearFailed",
    "lidarrPlayArriving",
    "requestsFromOthers",
    "requestRules",
    "requestWeeklyLimit",
    "getAlbumsKinds",
    "showPhysicalCollection",
    "shelfMissingList",
    "showSleeveNotes",
    "sleeveLookups",
    "showVinylSides",
    "flipPause",
    "showCrates",
    "crateShelves",
    "keepDiary",
    "diaryAuto",
    "showDlnaDevices",
    "translateTo",
    "showPronunciation",
    "pinsInLibrary",
    "includePlexHistory",
    "includeTautulliHistory",
    "includeLastfmHistory",
    "tautulliUrl",
    "showSetupGuides",
    "showHelpButtons",
];

/// How the window is laid out (the layout, the sidebar, Home's shortcuts):
/// right for one screen and wrong for another, so it never syncs, neither
/// in the sync file nor between paired devices. The look (theme, accent,
/// fonts, cover light, readout face) does, for the same feel everywhere.
pub const FORM_FACTOR_ONLY: &[&str] = &["layout", "homeShortcuts"];

/// Settings kept on this device only.
pub const DEVICE_SETTINGS: &[&str] = &[
    "requestGroupNotices",
    "discographyChip",
    "discographySort",
    "discographyReverse",
    "discographyView",
    "syncDiary",
    "spineWidthByTracks",
    "musicFolder",
    "musicFolderServer",
    "privateSession",
    "allowAutomation",
    "translationService",
    // The relay this device talks through: chosen per device, so another
    // device can never point this one at a host of its choosing.
    "listenRelay",
    "lookStepDone",
    "newLookOffered",
    "layoutOffered",
    "turntableColumn",
    "consoleColumns",
    "consoleSort",
    "consoleTree",
    "consoleDetails",
    "volume",
    "precacheCount",
    "artCacheMb",
    "outputDevice",
    "searchRecents",
    "mediaKeys",
    "mediaSession",
    "closeToTray",
    "launchAtLogin",
    "updateByItself",
    "notifyTrackChange",
    "actAsPlexPlayer",
    "loudnessLevel",
    "preampDb",
    "limiter",
    "eqEnabled",
    "eqBands",
    "eqPreset",
    "eqProfiles",
    "eqOutputs",
    "eqFallback",
    "eqLastOutput",
    "headphoneCorrection",
    "tuneHeadphones",
    "headphoneDeclined",
    "bitPerfectOutputs",
    "discordStatus",
    "discordShowUnreleased",
    "discordUnreleasedArt",
    "discordClearOnPause",
    "discordFindSong",
    "discordCoverArchive",
    "discordUploadArt",
    "discordUploadCovers",
    "discordCoverHost",
    "discordStatusLine",
    "showPlexAvatar",
    "libraries",
    "serverView",
    "readFileTags",
    "transcribeLyrics",
    "transcribeModel",
    "transcribeTwice",
    "transcribeGpu",
    "transcribeProcessor",
    "transcribePauseBusy",
    "transcribeFasterAway",
    "lyricsCheckAudio",
    "lyricsFixTiming",
    "showToMyDevices",
    "computerName",
    "showAirplayLocked",
    "downloadQuality",
    "downloadLimitGb",
    "downloadFolder",
    "downloadHomeOnly",
    "downloadLiked",
    "goOffline",
    "phoneMobileDownloads",
    "phoneKeepRecent",
    "phoneMobileQuality",
    "phoneHaptics",
    "phoneWidgetSong",
    "phoneWatchRoomGb",
    "carplayResume",
    "carplayOfflineDownloads",
    "carplayWords",
    "notifyNewReleases",
    "identifyBySound",
    "soundIdScope",
    "discordListenAlong",
    "syncEnabled",
    "syncFolder",
    "syncSettings",
    "syncLibrary",
    "syncFollows",
    "syncLyrics",
    "syncLooks",
    "syncDownloads",
    "syncPlays",
    "deviceSync",
    "deviceSyncAway",
    "deviceSyncWifiOnly",
    "homeSideLidarr",
    // Signed in, and keys kept, per device.
    "scrobbleLastfm",
    "scrobbleListenbrainz",
    "aiProvider",
    "miniplayerOnTop",
    "miniplayerTint",
    "miniplayerQueue",
    "miniplayerSideBySide",
    "miniplayerBounds",
    "nowPlayingFeed",
    "nowPlayingFeedPort",
    "allowStreamDeck",
    "subsonicCheckMinutes",
];

/// A partial update; absent fields are left alone.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub private_session: Option<bool>,
    #[serde(alias = "reportToPlex")]
    pub report_plays: Option<bool>,
    pub volume: Option<f32>,
    pub shuffle_style: Option<ShuffleStyle>,
    pub quality_home: Option<StreamQuality>,
    pub quality_away: Option<StreamQuality>,
    pub ease_on_weak_signal: Option<bool>,
    pub show_format_badge: Option<bool>,
    pub signal_path_badge: Option<bool>,
    pub resume_contexts: Option<bool>,
    pub precache_count: Option<u32>,
    pub popular_source: Option<PopularSource>,
    pub art_cache_mb: Option<u32>,
    pub artwork_colours: Option<bool>,
    pub reduce_motion: Option<ReduceMotion>,
    pub theme: Option<ThemeMode>,
    pub accent: Option<String>,
    pub follow_system: Option<bool>,
    pub new_look_offered: Option<bool>,
    pub record_motion: Option<RecordMotion>,
    pub tonearm_seek: Option<bool>,
    pub readout_face: Option<bool>,
    pub cover_light: Option<CoverLight>,
    /// Null clears it.
    #[serde(default, deserialize_with = "some_or_null")]
    pub theme_file: Option<Option<crate::themes::ThemeFile>>,
    pub layout: Option<crate::themes::Layout>,
    pub layout_offered: Option<bool>,
    pub turntable_column: Option<ColumnSize>,
    pub console_columns: Option<Vec<String>>,
    pub console_sort: Option<String>,
    pub console_tree: Option<u32>,
    pub console_details: Option<u32>,
    pub show_look_builder: Option<bool>,
    pub look_step_done: Option<bool>,
    pub home_shortcuts: Option<bool>,
    pub home_colour_wash: Option<bool>,
    pub search_suggestions: Option<bool>,
    pub search_typos: Option<bool>,
    pub music_links: Option<bool>,
    pub search_recents: Option<bool>,
    pub media_keys: Option<bool>,
    pub media_session: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub launch_at_login: Option<bool>,
    pub update_by_itself: Option<bool>,
    pub ab_loop_handles: Option<bool>,
    pub up_next_line: Option<bool>,
    pub volume_percent: Option<bool>,
    pub notify_track_change: Option<bool>,
    pub playlist_ask_duplicates: Option<bool>,
    pub playlist_new_name: Option<String>,
    pub info_wikipedia: Option<bool>,
    pub info_lastfm: Option<bool>,
    pub info_fanart: Option<bool>,
    pub info_audiodb: Option<bool>,
    pub info_listenbrainz: Option<bool>,
    pub info_musicbrainz: Option<bool>,
    pub info_listenbrainz_stats: Option<bool>,
    pub link_featured: Option<bool>,
    pub liked_means: Option<LikedMeans>,
    pub like_control_rows: Option<LikeControlRows>,
    pub show_plex_players: Option<bool>,
    pub act_as_plex_player: Option<bool>,
    pub move_stops_old_device: Option<bool>,
    pub crossfade: Option<CrossfadeMode>,
    pub crossfade_seconds: Option<u32>,
    pub crossfade_skip_albums: Option<bool>,
    pub automix: Option<bool>,
    pub automix_where: Option<crate::audio::automix::Reach>,
    pub automix_style: Option<crate::audio::automix::Feel>,
    pub leveling: Option<Leveling>,
    pub loudness_level: Option<LoudLevel>,
    pub preamp_db: Option<f32>,
    pub limiter: Option<bool>,
    pub eq_enabled: Option<bool>,
    pub tune_headphones: Option<bool>,
    /// Moving bands makes the curve custom.
    pub eq_bands: Option<[f32; EQ_BANDS]>,
    /// Selects a preset or profile (and its curve).
    pub eq_preset: Option<String>,
    pub share_public_links: Option<bool>,
    pub share_card_qr: Option<bool>,
    pub share_card_song_link: Option<bool>,
    pub show_cast_devices: Option<bool>,
    pub discord_status: Option<bool>,
    pub discord_show_unreleased: Option<bool>,
    pub discord_unreleased_art: Option<bool>,
    pub discord_clear_on_pause: Option<bool>,
    pub discord_find_song: Option<bool>,
    pub discord_cover_archive: Option<bool>,
    pub discord_upload_art: Option<bool>,
    pub discord_upload_covers: Option<bool>,
    pub discord_cover_host: Option<CoverHost>,
    pub discord_status_line: Option<StatusLine>,
    pub show_plex_avatar: Option<bool>,
    /// Every included library besides the main one (replaces the list).
    pub libraries: Option<Vec<String>>,
    /// "all" or a server tag.
    pub server_view: Option<String>,
    pub lyrics_mode: Option<LyricsMode>,
    pub lyrics_lrclib: Option<bool>,
    pub lyrics_prefer_own: Option<bool>,
    pub lyrics_show_add: Option<bool>,
    pub lyrics_live_timing: Option<bool>,
    pub full_window_hide_controls: Option<bool>,
    pub read_file_tags: Option<bool>,
    pub rescan_after_tag_edit: Option<bool>,
    pub ask_before_many_files: Option<bool>,
    pub explicit_content: Option<ExplicitContent>,
    pub show_fan_edits: Option<bool>,
    pub count_unmatched_unreleased: Option<bool>,
    pub check_unmatched_musicbrainz: Option<bool>,
    pub explicit_lookup: Option<bool>,
    pub group_editions: Option<bool>,
    pub plex_edit_show: Option<bool>,
    pub plex_edit_lock: Option<bool>,
    pub plex_edit_match_unreleased: Option<bool>,
    pub drag_and_drop: Option<bool>,
    pub transcribe_lyrics: Option<bool>,
    pub transcribe_model: Option<crate::lyrics::transcribe::model::ModelKind>,
    pub transcribe_twice: Option<bool>,
    pub transcribe_gpu: Option<crate::lyrics::transcribe::gpu::GpuMode>,
    pub transcribe_processor: Option<crate::lyrics::transcribe::pace::ProcessorUse>,
    pub transcribe_pause_busy: Option<bool>,
    pub transcribe_faster_away: Option<bool>,
    pub show_auto_lyrics: Option<bool>,
    pub sync_transcriptions: Option<bool>,
    pub share_transcriptions: Option<bool>,
    pub share_transcriptions_unreleased: Option<bool>,
    pub lyrics_check_audio: Option<bool>,
    pub lyrics_fix_timing: Option<bool>,
    pub lyrics_released_for_versions: Option<bool>,
    pub lyrics_official_first: Option<bool>,
    pub show_to_my_devices: Option<bool>,
    /// Trimmed; empty goes back to the OS computer name.
    pub computer_name: Option<String>,
    pub show_airplay_locked: Option<bool>,
    pub download_quality: Option<DownloadQuality>,
    pub download_limit_gb: Option<u32>,
    pub download_home_only: Option<bool>,
    pub download_liked: Option<bool>,
    pub go_offline: Option<bool>,
    pub phone_mobile_downloads: Option<bool>,
    /// One of PHONE_KEEP_RECENT_CHOICES.
    pub phone_keep_recent: Option<u32>,
    pub phone_mobile_quality: Option<MobileQuality>,
    pub phone_haptics: Option<bool>,
    pub phone_widget_song: Option<bool>,
    /// One of PHONE_WATCH_ROOM_CHOICES.
    pub phone_watch_room_gb: Option<u32>,
    pub carplay_resume: Option<bool>,
    pub carplay_offline_downloads: Option<bool>,
    pub carplay_words: Option<CarWords>,
    pub siri_dislike_hides: Option<bool>,
    pub visualizer_cover_tap: Option<bool>,
    pub visualizer_style: Option<VisualizerStyle>,
    pub device_format: Option<crate::devices::DeviceFormat>,
    pub device_delete_removed: Option<bool>,
    pub home_mixes: Option<bool>,
    pub home_on_this_day: Option<bool>,
    pub home_time_travel: Option<bool>,
    pub home_records_first: Option<bool>,
    pub mix_variety: Option<crate::mixes::Variety>,
    pub mix_exclude_artists: Option<Vec<String>>,
    pub mix_exclude_genres: Option<Vec<String>>,
    pub mix_exclude_albums: Option<Vec<String>>,
    pub mix_unreleased: Option<bool>,
    /// 1, 3 or 6.
    pub daylist_hours: Option<u32>,
    pub queue_end: Option<QueueEnd>,
    pub smart_shuffle: Option<bool>,
    pub playlist_fits: Option<bool>,
    pub show_friend_activity: Option<bool>,
    pub share_activity: Option<bool>,
    pub whats_new_announcements: Option<bool>,
    pub notify_new_releases: Option<bool>,
    pub listen_guests_control: Option<bool>,
    pub listen_relay: Option<String>,
    /// 1, 24 or 168.
    pub listen_invite_hours: Option<u32>,
    pub listen_name: Option<String>,
    pub listen_hide_unreleased: Option<bool>,
    pub collab_playlists: Option<bool>,
    pub blends: Option<bool>,
    pub share_unreleased: Option<bool>,
    pub share_offer_server: Option<bool>,
    pub unreleased_sharing: Option<UnreleasedSharing>,
    pub share_default_libraries: Option<Vec<String>>,
    pub share_hide_unreleased: Option<bool>,
    pub share_allow_downloads: Option<bool>,
    pub share_accept_invites: Option<bool>,
    pub discord_listen_along: Option<bool>,
    pub sync_enabled: Option<bool>,
    pub sync_settings: Option<bool>,
    pub sync_library: Option<bool>,
    pub sync_follows: Option<bool>,
    pub sync_lyrics: Option<bool>,
    pub sync_looks: Option<bool>,
    pub sync_downloads: Option<bool>,
    pub sync_plays: Option<bool>,
    pub device_sync: Option<bool>,
    pub device_sync_away: Option<bool>,
    pub device_sync_wifi_only: Option<bool>,
    pub home_side_lidarr: Option<bool>,
    pub bridge_lyrics: Option<bool>,
    pub bridge_lyrics_hours: Option<crate::homeside::wire::NightHours>,
    pub bridge_lidarr: Option<bool>,
    pub bookmarks_in_library: Option<bool>,
    pub stats_page: Option<bool>,
    pub stats_strip: Option<bool>,
    #[serde(alias = "monthlyStatsOnProfile")]
    pub monthly_stats: Option<bool>,
    pub stats_compare: Option<bool>,
    pub wrapped_top_songs: Option<bool>,
    pub top_songs_show_plays: Option<bool>,
    pub show_lineage: Option<bool>,
    pub show_describe_playlist: Option<bool>,
    pub show_sound_map: Option<bool>,
    pub artist_aliases_auto: Option<bool>,
    pub compare_level_match: Option<bool>,
    pub scrobble_lastfm: Option<bool>,
    pub scrobble_listenbrainz: Option<bool>,
    pub scrobble_unreleased: Option<bool>,
    pub ai_provider: Option<crate::smart::prompt::AiProvider>,
    pub ai_model: Option<String>,
    pub lidarr_url: Option<String>,
    pub lidarr_away_url: Option<String>,
    pub show_missing_releases: Option<bool>,
    pub lidarr_staging_folder: Option<String>,
    pub upgrades_ask: Option<bool>,
    pub better_copies: Option<bool>,
    pub better_copies_aim: Option<crate::lidarr::modes::Target>,
    pub lidarr_scan_after_import: Option<bool>,
    pub lidarr_free_staging: Option<bool>,
    pub lidarr_practice_until: Option<i64>,
    pub upgrade_official_prefix: Option<String>,
    pub miniplayer_on_top: Option<bool>,
    pub miniplayer_tint: Option<bool>,
    pub miniplayer_queue: Option<bool>,
    pub miniplayer_side_by_side: Option<bool>,
    pub power_keys: Option<bool>,
    pub hint_key: Option<HintKey>,
    pub now_playing_feed: Option<bool>,
    pub now_playing_feed_port: Option<u16>,
    pub allow_stream_deck: Option<bool>,
    pub import_sources: Option<Vec<String>>,
    pub streaming_recheck: Option<bool>,
    pub streaming_liked: Option<bool>,
    pub streaming_playlists: Option<bool>,
    pub streaming_albums: Option<bool>,
    pub streaming_follows: Option<bool>,
    pub streaming_remove: Option<bool>,
    pub show_played_a_lot: Option<bool>,
    pub played_min_plays: Option<u32>,
    pub played_period: Option<String>,
    pub played_skip_sleep: Option<bool>,
    pub bring_in: Option<bool>,
    pub bring_in_waves: Option<Vec<u32>>,
    pub bring_in_per_day: Option<u32>,
    pub bring_in_min_free_gb: Option<u32>,
    pub bring_in_max_queue: Option<u32>,
    pub bring_like_arrivals: Option<bool>,
    pub bring_fill_playlists: Option<bool>,
    pub bring_get_new: Option<bool>,
    pub archive_folder_keywords: Option<Vec<String>>,
    pub release_status_tag: Option<String>,
    pub release_status_values: Option<Vec<crate::tags::provenance::ValueMap>>,
    pub show_era_cards: Option<bool>,
    pub show_version_counts: Option<bool>,
    pub library_doctor: Option<bool>,
    pub doctor_checks: Option<crate::doctor::Checks>,
    pub doctor_cover_px: Option<u32>,
    pub release_radar: Option<bool>,
    pub radar_notify: Option<bool>,
    pub follow_get: Option<bool>,
    pub follow_singles: Option<bool>,
    pub follow_recent: Option<bool>,
    pub auto_request_cap: Option<u32>,
    pub identify_by_sound: Option<bool>,
    pub sound_id_scope: Option<crate::soundid::Scope>,
    pub subsonic_check_minutes: Option<u32>,
    pub save_queue_on_server: Option<bool>,
    pub catalogue_search: Option<bool>,
    pub fans_also_like_catalogue: Option<bool>,
    pub home_new_to_you: Option<bool>,
    pub dismissed_artists: Option<Vec<crate::discover::Dismissed>>,
    pub catalogue_source: Option<String>,
    pub ask_before_get: Option<bool>,
    pub lidarr_tap_to_get: Option<bool>,
    pub lidarr_prefer_fastest: Option<bool>,
    pub lidarr_clear_failed: Option<bool>,
    pub lidarr_play_arriving: Option<bool>,
    pub requests_from_others: Option<bool>,
    pub request_rules: Option<Vec<RequestRule>>,
    pub request_weekly_limit: Option<u32>,
    pub request_group_notices: Option<bool>,
    pub get_albums_kinds: Option<Vec<String>>,
    pub discography_chip: Option<String>,
    pub discography_sort: Option<String>,
    pub discography_reverse: Option<bool>,
    pub discography_view: Option<String>,
    pub show_physical_collection: Option<bool>,
    pub shelf_missing_list: Option<bool>,
    pub show_sleeve_notes: Option<bool>,
    pub sleeve_lookups: Option<bool>,
    pub show_vinyl_sides: Option<bool>,
    pub flip_pause: Option<bool>,
    pub show_crates: Option<bool>,
    pub crate_shelves: Option<bool>,
    pub keep_diary: Option<bool>,
    pub diary_auto: Option<bool>,
    pub sync_diary: Option<bool>,
    pub show_dlna_devices: Option<bool>,
    pub allow_automation: Option<bool>,
    pub translate_to: Option<String>,
    pub translation_service: Option<String>,
    pub show_pronunciation: Option<bool>,
    pub pins_in_library: Option<bool>,
    pub spine_width_by_tracks: Option<bool>,
    pub include_plex_history: Option<bool>,
    pub include_tautulli_history: Option<bool>,
    pub include_lastfm_history: Option<bool>,
    pub tautulli_url: Option<String>,
    pub show_setup_guides: Option<bool>,
    pub show_help_buttons: Option<bool>,
}

impl SettingsPatch {
    /// Whether the patch changes the miniplayer (both windows hear about it).
    pub fn touches_miniplayer(&self) -> bool {
        self.miniplayer_on_top.is_some() || self.miniplayer_tint.is_some()
            || self.miniplayer_queue.is_some()
            || self.miniplayer_side_by_side.is_some()
    }
}

impl SettingsPatch {
    /// Whether the patch changes what goes in mixes.
    pub fn touches_mixes(&self) -> bool {
        self.mix_variety.is_some()
            || self.mix_exclude_artists.is_some()
            || self.mix_exclude_genres.is_some()
            || self.mix_exclude_albums.is_some()
            || self.mix_unreleased.is_some()
            || self.daylist_hours.is_some()
            || self.explicit_content.is_some()
            || self.show_fan_edits.is_some()
            || self.count_unmatched_unreleased.is_some()
            || self.check_unmatched_musicbrainz.is_some()
            || self.liked_means.is_some()
    }

    /// Whether the patch touches Automix (its fades follow the crossfade length).
    pub fn touches_automix(&self) -> bool {
        self.automix.is_some()
            || self.automix_where.is_some()
            || self.automix_style.is_some()
            || self.crossfade.is_some()
            || self.crossfade_seconds.is_some()
    }

    /// Whether the patch touches the player's sound stage.
    pub fn touches_dsp(&self) -> bool {
        self.crossfade.is_some()
            || self.crossfade_seconds.is_some()
            || self.crossfade_skip_albums.is_some()
            || self.leveling.is_some()
            || self.loudness_level.is_some()
            || self.preamp_db.is_some()
            || self.limiter.is_some()
            || self.eq_enabled.is_some()
            || self.tune_headphones.is_some()
            || self.eq_bands.is_some()
            || self.eq_preset.is_some()
    }
}

fn set<T: Copy>(dst: &mut T, v: Option<T>) {
    if let Some(v) = v {
        *dst = v;
    }
}

impl Settings {
    pub fn apply(&mut self, p: &SettingsPatch) -> AppResult<()> {
        if let Some(v) = p.volume {
            if !v.is_finite() {
                return Err(AppError::Invalid("volume must be a number".into()));
            }
            self.volume = v.clamp(0.0, 1.0);
        }
        set(&mut self.private_session, p.private_session);
        set(&mut self.report_plays, p.report_plays);
        set(&mut self.automix, p.automix);
        set(&mut self.automix_where, p.automix_where);
        set(&mut self.automix_style, p.automix_style);
        set(&mut self.shuffle_style, p.shuffle_style);
        set(&mut self.quality_home, p.quality_home);
        set(&mut self.quality_away, p.quality_away);
        set(&mut self.ease_on_weak_signal, p.ease_on_weak_signal);
        set(&mut self.show_format_badge, p.show_format_badge);
        set(&mut self.signal_path_badge, p.signal_path_badge);
        set(&mut self.resume_contexts, p.resume_contexts);
        set(&mut self.precache_count, p.precache_count);
        set(&mut self.popular_source, p.popular_source);
        set(&mut self.art_cache_mb, p.art_cache_mb);
        set(&mut self.artwork_colours, p.artwork_colours);
        set(&mut self.reduce_motion, p.reduce_motion);
        set(&mut self.theme, p.theme);
        set(&mut self.follow_system, p.follow_system);
        set(&mut self.new_look_offered, p.new_look_offered);
        set(&mut self.record_motion, p.record_motion);
        set(&mut self.tonearm_seek, p.tonearm_seek);
        set(&mut self.readout_face, p.readout_face);
        set(&mut self.cover_light, p.cover_light);
        if let Some(a) = &p.accent {
            self.accent = crate::themes::accent_value(a)
                .ok_or_else(|| AppError::Invalid("Accent colours are a preset or a colour like #A1B2C3.".into()))?;
        }
        if let Some(f) = &p.theme_file {
            if let Some(t) = f {
                crate::themes::check(t).map_err(AppError::Invalid)?;
            }
            self.theme_file = f.clone();
        }
        if let Some(l) = &p.layout {
            if let Some(why) = crate::themes::layout_problem(l) {
                return Err(AppError::Invalid(why));
            }
            self.layout = l.clone();
        }
        set(&mut self.layout_offered, p.layout_offered);
        set(&mut self.turntable_column, p.turntable_column);
        if let Some(c) = &p.console_columns {
            self.console_columns = clean_console_columns(c)?;
        }
        if let Some(s) = &p.console_sort {
            if !console_sort_ok(s) {
                return Err(AppError::Invalid("Sort by one of the table's columns.".into()));
            }
            self.console_sort = s.clone();
        }
        set(&mut self.console_tree, p.console_tree);
        set(&mut self.console_details, p.console_details);
        set(&mut self.show_look_builder, p.show_look_builder);
        set(&mut self.look_step_done, p.look_step_done);
        set(&mut self.home_shortcuts, p.home_shortcuts);
        set(&mut self.home_colour_wash, p.home_colour_wash);
        set(&mut self.search_suggestions, p.search_suggestions);
        set(&mut self.search_typos, p.search_typos);
        set(&mut self.music_links, p.music_links);
        set(&mut self.search_recents, p.search_recents);
        set(&mut self.media_keys, p.media_keys);
        set(&mut self.media_session, p.media_session);
        set(&mut self.close_to_tray, p.close_to_tray);
        set(&mut self.launch_at_login, p.launch_at_login);
        set(&mut self.update_by_itself, p.update_by_itself);
        set(&mut self.ab_loop_handles, p.ab_loop_handles);
        set(&mut self.up_next_line, p.up_next_line);
        set(&mut self.volume_percent, p.volume_percent);
        set(&mut self.notify_track_change, p.notify_track_change);
        set(&mut self.playlist_ask_duplicates, p.playlist_ask_duplicates);
        set(&mut self.info_wikipedia, p.info_wikipedia);
        set(&mut self.info_lastfm, p.info_lastfm);
        set(&mut self.info_fanart, p.info_fanart);
        set(&mut self.info_audiodb, p.info_audiodb);
        set(&mut self.info_listenbrainz, p.info_listenbrainz);
        set(&mut self.info_musicbrainz, p.info_musicbrainz);
        set(&mut self.info_listenbrainz_stats, p.info_listenbrainz_stats);
        set(&mut self.link_featured, p.link_featured);
        set(&mut self.liked_means, p.liked_means);
        set(&mut self.like_control_rows, p.like_control_rows);
        set(&mut self.show_plex_players, p.show_plex_players);
        set(&mut self.act_as_plex_player, p.act_as_plex_player);
        set(&mut self.move_stops_old_device, p.move_stops_old_device);
        set(&mut self.share_public_links, p.share_public_links);
        set(&mut self.share_card_qr, p.share_card_qr);
        set(&mut self.share_card_song_link, p.share_card_song_link);
        set(&mut self.miniplayer_on_top, p.miniplayer_on_top);
        set(&mut self.miniplayer_tint, p.miniplayer_tint);
        set(&mut self.miniplayer_queue, p.miniplayer_queue);
        set(&mut self.miniplayer_side_by_side, p.miniplayer_side_by_side);
        set(&mut self.power_keys, p.power_keys);
        set(&mut self.hint_key, p.hint_key);
        set(&mut self.now_playing_feed, p.now_playing_feed);
        set(&mut self.allow_stream_deck, p.allow_stream_deck);
        if let Some(port) = p.now_playing_feed_port {
            if port < crate::feed::PORT_MIN {
                return Err(AppError::Invalid("Pick a port from 1024 to 65535.".into()));
            }
            self.now_playing_feed_port = port;
        }
        set(&mut self.show_cast_devices, p.show_cast_devices);
        set(&mut self.discord_status, p.discord_status);
        set(&mut self.discord_show_unreleased, p.discord_show_unreleased);
        set(&mut self.discord_unreleased_art, p.discord_unreleased_art);
        set(&mut self.discord_clear_on_pause, p.discord_clear_on_pause);
        set(&mut self.discord_find_song, p.discord_find_song);
        set(&mut self.discord_cover_archive, p.discord_cover_archive);
        set(&mut self.discord_upload_art, p.discord_upload_art);
        set(&mut self.discord_upload_covers, p.discord_upload_covers);
        set(&mut self.discord_cover_host, p.discord_cover_host);
        set(&mut self.discord_status_line, p.discord_status_line);
        set(&mut self.show_plex_avatar, p.show_plex_avatar);
        if let Some(v) = &p.libraries {
            self.libraries = crate::libraries::tidy(v)?;
        }
        if let Some(v) = &p.server_view {
            let v = v.trim();
            if v != "all" && !crate::sid::is_tag(v) {
                return Err(AppError::Invalid("Choose All servers or one of your servers.".into()));
            }
            self.server_view = v.to_string();
        }
        set(&mut self.lyrics_mode, p.lyrics_mode);
        set(&mut self.lyrics_lrclib, p.lyrics_lrclib);
        set(&mut self.lyrics_prefer_own, p.lyrics_prefer_own);
        set(&mut self.lyrics_show_add, p.lyrics_show_add);
        set(&mut self.lyrics_live_timing, p.lyrics_live_timing);
        set(&mut self.full_window_hide_controls, p.full_window_hide_controls);
        set(&mut self.read_file_tags, p.read_file_tags);
        set(&mut self.rescan_after_tag_edit, p.rescan_after_tag_edit);
        set(&mut self.ask_before_many_files, p.ask_before_many_files);
        set(&mut self.explicit_content, p.explicit_content);
        set(&mut self.show_fan_edits, p.show_fan_edits);
        set(&mut self.count_unmatched_unreleased, p.count_unmatched_unreleased);
        set(&mut self.check_unmatched_musicbrainz, p.check_unmatched_musicbrainz);
        set(&mut self.explicit_lookup, p.explicit_lookup);
        set(&mut self.group_editions, p.group_editions);
        set(&mut self.plex_edit_show, p.plex_edit_show);
        set(&mut self.plex_edit_lock, p.plex_edit_lock);
        set(&mut self.plex_edit_match_unreleased, p.plex_edit_match_unreleased);
        set(&mut self.drag_and_drop, p.drag_and_drop);
        set(&mut self.transcribe_lyrics, p.transcribe_lyrics);
        set(&mut self.transcribe_model, p.transcribe_model.map(Some));
        set(&mut self.transcribe_twice, p.transcribe_twice);
        set(&mut self.transcribe_gpu, p.transcribe_gpu);
        set(&mut self.transcribe_processor, p.transcribe_processor);
        set(&mut self.transcribe_pause_busy, p.transcribe_pause_busy);
        set(&mut self.transcribe_faster_away, p.transcribe_faster_away);
        set(&mut self.show_auto_lyrics, p.show_auto_lyrics);
        set(&mut self.sync_transcriptions, p.sync_transcriptions);
        set(&mut self.share_transcriptions, p.share_transcriptions);
        set(&mut self.share_transcriptions_unreleased, p.share_transcriptions_unreleased);
        set(&mut self.lyrics_check_audio, p.lyrics_check_audio);
        set(&mut self.lyrics_fix_timing, p.lyrics_fix_timing);
        set(&mut self.lyrics_released_for_versions, p.lyrics_released_for_versions);
        set(&mut self.lyrics_official_first, p.lyrics_official_first);
        set(&mut self.show_to_my_devices, p.show_to_my_devices);
        set(&mut self.show_airplay_locked, p.show_airplay_locked);
        set(&mut self.download_quality, p.download_quality);
        set(&mut self.download_limit_gb, p.download_limit_gb);
        set(&mut self.download_home_only, p.download_home_only);
        set(&mut self.download_liked, p.download_liked);
        set(&mut self.go_offline, p.go_offline);
        set(&mut self.phone_mobile_downloads, p.phone_mobile_downloads);
        set(&mut self.phone_mobile_quality, p.phone_mobile_quality);
        set(&mut self.phone_haptics, p.phone_haptics);
        set(&mut self.phone_widget_song, p.phone_widget_song);
        set(&mut self.carplay_resume, p.carplay_resume);
        set(&mut self.carplay_offline_downloads, p.carplay_offline_downloads);
        set(&mut self.carplay_words, p.carplay_words);
        set(&mut self.siri_dislike_hides, p.siri_dislike_hides);
        set(&mut self.visualizer_cover_tap, p.visualizer_cover_tap);
        set(&mut self.visualizer_style, p.visualizer_style);
        if let Some(n) = p.phone_keep_recent {
            if !PHONE_KEEP_RECENT_CHOICES.contains(&n) {
                return Err(AppError::Invalid("Keep 0, 25, 50, 100, 250 or 500 recent songs.".into()));
            }
            self.phone_keep_recent = n;
        }
        if let Some(n) = p.phone_watch_room_gb {
            if !PHONE_WATCH_ROOM_CHOICES.contains(&n) {
                return Err(AppError::Invalid("Keep 1, 2, 4 or 8 GB on the watch.".into()));
            }
            self.phone_watch_room_gb = n;
        }
        set(&mut self.device_format, p.device_format);
        set(&mut self.device_delete_removed, p.device_delete_removed);
        set(&mut self.home_mixes, p.home_mixes);
        set(&mut self.home_on_this_day, p.home_on_this_day);
        set(&mut self.home_time_travel, p.home_time_travel);
        set(&mut self.home_records_first, p.home_records_first);
        set(&mut self.mix_variety, p.mix_variety);
        set(&mut self.mix_unreleased, p.mix_unreleased);
        set(&mut self.queue_end, p.queue_end);
        set(&mut self.smart_shuffle, p.smart_shuffle);
        set(&mut self.playlist_fits, p.playlist_fits);
        set(&mut self.sync_enabled, p.sync_enabled);
        set(&mut self.sync_settings, p.sync_settings);
        set(&mut self.sync_library, p.sync_library);
        set(&mut self.sync_follows, p.sync_follows);
        set(&mut self.sync_lyrics, p.sync_lyrics);
        set(&mut self.sync_looks, p.sync_looks);
        set(&mut self.sync_downloads, p.sync_downloads);
        set(&mut self.sync_plays, p.sync_plays);
        set(&mut self.device_sync, p.device_sync);
        set(&mut self.device_sync_away, p.device_sync_away);
        set(&mut self.device_sync_wifi_only, p.device_sync_wifi_only);
        set(&mut self.home_side_lidarr, p.home_side_lidarr);
        set(&mut self.bridge_lyrics, p.bridge_lyrics);
        set(&mut self.bridge_lyrics_hours, p.bridge_lyrics_hours);
        set(&mut self.bridge_lidarr, p.bridge_lidarr);
        if let Some(h) = p.daylist_hours {
            if !DAYLIST_HOURS.contains(&h) {
                return Err(AppError::Invalid("The daylist refreshes every 1, 3 or 6 hours.".into()));
            }
            self.daylist_hours = h;
        }
        let tidy = |v: &Vec<String>| {
            let mut out: Vec<String> = Vec::new();
            for x in v.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
                if !out.iter().any(|o| o.eq_ignore_ascii_case(x)) {
                    out.push(x.to_string());
                }
            }
            out
        };
        if let Some(v) = &p.mix_exclude_artists {
            self.mix_exclude_artists = tidy(v);
        }
        if let Some(v) = &p.mix_exclude_genres {
            self.mix_exclude_genres = tidy(v);
        }
        if let Some(v) = &p.mix_exclude_albums {
            self.mix_exclude_albums = tidy(v);
        }
        if let Some(v) = &p.archive_folder_keywords {
            let v = tidy(v);
            if v.len() > FOLDER_KEYWORDS_MAX
                || v.iter().any(|k| k.chars().count() > FOLDER_KEYWORD_LEN_MAX || k.chars().any(|c| c.is_control() || c == '/' || c == '\\'))
            {
                return Err(AppError::Invalid(format!(
                    "Up to {FOLDER_KEYWORDS_MAX} folder names, each a word or two without slashes."
                )));
            }
            self.archive_folder_keywords = v;
        }
        if let Some(t) = &p.release_status_tag {
            let t = t.trim();
            if t.chars().count() > STATUS_TAG_LEN_MAX || t.chars().any(|c| c.is_control() || c == '=') {
                return Err(AppError::Invalid(format!("A tag name of up to {STATUS_TAG_LEN_MAX} characters, without an equals sign.")));
            }
            // "Auto" and blank both mean Auto.
            self.release_status_tag = crate::tags::provenance::clean_tag(t).map(|_| t.to_string()).unwrap_or_default();
        }
        if let Some(v) = &p.release_status_values {
            let mut out: Vec<crate::tags::provenance::ValueMap> = Vec::new();
            for m in v {
                let value = m.value.trim();
                if value.is_empty() {
                    continue;
                }
                if value.chars().count() > STATUS_VALUE_LEN_MAX || value.chars().any(char::is_control) {
                    return Err(AppError::Invalid(format!("Each value can be up to {STATUS_VALUE_LEN_MAX} characters.")));
                }
                // The same value again replaces the earlier one.
                let fold = crate::tags::provenance::fold_value(value);
                out.retain(|o| crate::tags::provenance::fold_value(&o.value) != fold);
                out.push(crate::tags::provenance::ValueMap { value: value.to_string(), status: m.status });
            }
            if out.len() > STATUS_VALUES_MAX {
                return Err(AppError::Invalid(format!("Up to {STATUS_VALUES_MAX} values.")));
            }
            self.release_status_values = out;
        }
        set(&mut self.show_era_cards, p.show_era_cards);
        set(&mut self.show_version_counts, p.show_version_counts);
        set(&mut self.library_doctor, p.library_doctor);
        set(&mut self.doctor_checks, p.doctor_checks);
        if let Some(px) = p.doctor_cover_px {
            if !crate::doctor::COVER_PX_CHOICES.contains(&px) {
                return Err(AppError::Invalid("Pick one of the cover sizes offered.".into()));
            }
            self.doctor_cover_px = px;
        }
        set(&mut self.release_radar, p.release_radar);
        set(&mut self.radar_notify, p.radar_notify);
        set(&mut self.follow_get, p.follow_get);
        set(&mut self.follow_singles, p.follow_singles);
        set(&mut self.follow_recent, p.follow_recent);
        set(&mut self.identify_by_sound, p.identify_by_sound);
        set(&mut self.sound_id_scope, p.sound_id_scope);
        if let Some(cap) = p.auto_request_cap {
            if !crate::radar::CAP_CHOICES.contains(&cap) {
                return Err(AppError::Invalid("Pick one of the daily limits offered.".into()));
            }
            self.auto_request_cap = cap;
        }
        if let Some(m) = p.subsonic_check_minutes {
            if !SUBSONIC_CHECK_CHOICES.contains(&m) {
                return Err(AppError::Invalid("Pick one of the times offered.".into()));
            }
            self.subsonic_check_minutes = m;
        }
        set(&mut self.save_queue_on_server, p.save_queue_on_server);
        set(&mut self.catalogue_search, p.catalogue_search);
        set(&mut self.fans_also_like_catalogue, p.fans_also_like_catalogue);
        set(&mut self.home_new_to_you, p.home_new_to_you);
        if let Some(src) = &p.catalogue_source {
            if !matches!(src.as_str(), "lidarr" | "musicbrainz") {
                return Err(AppError::Invalid("Pick Lidarr or MusicBrainz.".into()));
            }
            self.catalogue_source = src.clone();
        }
        set(&mut self.ask_before_get, p.ask_before_get);
        set(&mut self.lidarr_tap_to_get, p.lidarr_tap_to_get);
        set(&mut self.lidarr_prefer_fastest, p.lidarr_prefer_fastest);
        set(&mut self.lidarr_clear_failed, p.lidarr_clear_failed);
        set(&mut self.lidarr_play_arriving, p.lidarr_play_arriving);
        set(&mut self.requests_from_others, p.requests_from_others);
        set(&mut self.request_group_notices, p.request_group_notices);
        if let Some(r) = &p.request_rules {
            self.request_rules = tidy_request_rules(r);
        }
        if let Some(n) = p.request_weekly_limit {
            if !REQUEST_LIMIT_CHOICES.contains(&n) {
                return Err(AppError::Invalid("Pick one of the limits offered.".into()));
            }
            self.request_weekly_limit = n;
        }
        if let Some(k) = &p.get_albums_kinds {
            self.get_albums_kinds = crate::discover::clean_kinds(k);
        }
        if let Some(c) = &p.discography_chip {
            self.discography_chip = discography_chip(c)?;
        }
        if let Some(o) = &p.discography_sort {
            if !matches!(o.as_str(), "date" | "name") {
                return Err(AppError::Invalid("Sort by release date or by name.".into()));
            }
            self.discography_sort = o.clone();
        }
        set(&mut self.discography_reverse, p.discography_reverse);
        if let Some(v) = &p.discography_view {
            if !matches!(v.as_str(), "list" | "grid") {
                return Err(AppError::Invalid("Show the discography as a list or a grid.".into()));
            }
            self.discography_view = v.clone();
        }
        set(&mut self.show_dlna_devices, p.show_dlna_devices);
        set(&mut self.allow_automation, p.allow_automation);
        if let Some(l) = &p.translate_to { self.translate_to = crate::lyrics::translate::language(l).ok_or_else(|| AppError::Invalid("Pick a language to translate into.".into()))?; }
        if let Some(u) = &p.translation_service { self.translation_service = if u.trim().is_empty() { String::new() } else { crate::lyrics::translate::service_url(u).ok_or_else(|| AppError::Invalid("The translation service is a web address like https://translate.example.com.".into()))? }; }
        set(&mut self.show_pronunciation, p.show_pronunciation);
        set(&mut self.pins_in_library, p.pins_in_library);
        set(&mut self.spine_width_by_tracks, p.spine_width_by_tracks);
        set(&mut self.include_plex_history, p.include_plex_history);
        set(&mut self.include_tautulli_history, p.include_tautulli_history);
        set(&mut self.include_lastfm_history, p.include_lastfm_history);
        set(&mut self.show_setup_guides, p.show_setup_guides);
        set(&mut self.show_help_buttons, p.show_help_buttons);
        if let Some(u) = &p.tautulli_url {
            self.tautulli_url = tautulli_url(u)?;
        }
        if let Some(list) = &p.dismissed_artists {
            self.dismissed_artists = crate::discover::tidy_dismissed(list);
        }
        set(&mut self.show_physical_collection, p.show_physical_collection);
        set(&mut self.shelf_missing_list, p.shelf_missing_list);
        set(&mut self.show_sleeve_notes, p.show_sleeve_notes);
        set(&mut self.sleeve_lookups, p.sleeve_lookups);
        set(&mut self.show_vinyl_sides, p.show_vinyl_sides);
        set(&mut self.flip_pause, p.flip_pause);
        set(&mut self.show_crates, p.show_crates);
        set(&mut self.crate_shelves, p.crate_shelves);
        set(&mut self.keep_diary, p.keep_diary);
        set(&mut self.diary_auto, p.diary_auto);
        set(&mut self.sync_diary, p.sync_diary);
        set(&mut self.show_friend_activity, p.show_friend_activity);
        set(&mut self.share_activity, p.share_activity);
        set(&mut self.whats_new_announcements, p.whats_new_announcements);
        set(&mut self.notify_new_releases, p.notify_new_releases);
        set(&mut self.listen_guests_control, p.listen_guests_control);
        set(&mut self.listen_hide_unreleased, p.listen_hide_unreleased);
        set(&mut self.collab_playlists, p.collab_playlists);
        set(&mut self.blends, p.blends);
        set(&mut self.share_unreleased, p.share_unreleased);
        set(&mut self.share_offer_server, p.share_offer_server);
        set(&mut self.unreleased_sharing, p.unreleased_sharing);
        set(&mut self.share_hide_unreleased, p.share_hide_unreleased);
        set(&mut self.share_allow_downloads, p.share_allow_downloads);
        set(&mut self.share_accept_invites, p.share_accept_invites);
        if let Some(v) = &p.share_default_libraries {
            let mut out: Vec<String> = Vec::new();
            for id in v {
                let id = id.trim();
                if id.is_empty() || id.len() > 10 || !id.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(AppError::Invalid("That isn't a music library on your server.".into()));
                }
                if !out.iter().any(|x| x == id) {
                    out.push(id.to_string());
                }
            }
            if out.len() > crate::libraries::MAX_LIBRARIES {
                return Err(AppError::Invalid("Too many libraries.".into()));
            }
            self.share_default_libraries = out;
        }
        if let Some(r) = &p.listen_relay {
            self.listen_relay = if r.trim().is_empty() {
                String::new()
            } else {
                crate::social::listen::invite::relay_url(r)
                    .ok_or_else(|| AppError::Invalid("The relay is a web address like https://ntfy.example.com.".into()))?
            };
        }
        if let Some(h) = p.listen_invite_hours {
            if !crate::social::listen::INVITE_HOURS.contains(&h) {
                return Err(AppError::Invalid("Invites expire after 1 hour, 24 hours or 7 days.".into()));
            }
            self.listen_invite_hours = h;
        }
        if let Some(n) = &p.listen_name {
            let n = n.trim();
            if n.chars().count() > crate::social::listen::NAME_MAX || n.chars().any(char::is_control) {
                return Err(AppError::Invalid("Names can be up to 40 characters.".into()));
            }
            self.listen_name = n.to_string();
        }
        set(&mut self.discord_listen_along, p.discord_listen_along);
        set(&mut self.bookmarks_in_library, p.bookmarks_in_library);
        set(&mut self.stats_page, p.stats_page);
        set(&mut self.stats_strip, p.stats_strip);
        set(&mut self.monthly_stats, p.monthly_stats);
        set(&mut self.stats_compare, p.stats_compare);
        set(&mut self.wrapped_top_songs, p.wrapped_top_songs);
        set(&mut self.top_songs_show_plays, p.top_songs_show_plays);
        set(&mut self.show_lineage, p.show_lineage);
        set(&mut self.show_describe_playlist, p.show_describe_playlist);
        set(&mut self.show_sound_map, p.show_sound_map);
        set(&mut self.artist_aliases_auto, p.artist_aliases_auto);
        set(&mut self.compare_level_match, p.compare_level_match);
        set(&mut self.scrobble_lastfm, p.scrobble_lastfm);
        set(&mut self.scrobble_listenbrainz, p.scrobble_listenbrainz);
        set(&mut self.scrobble_unreleased, p.scrobble_unreleased);
        set(&mut self.ai_provider, p.ai_provider);
        if let Some(m) = &p.ai_model {
            let m = m.trim();
            let ok = m.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '@' | '/'));
            if m.chars().count() > AI_MODEL_MAX || !ok {
                return Err(AppError::Invalid("Model names are letters, numbers, dots and dashes.".into()));
            }
            self.ai_model = if m.is_empty() { crate::smart::prompt::DEFAULT_MODEL.to_string() } else { m.to_string() };
        }
        if let Some(u) = &p.lidarr_url {
            self.lidarr_url = lidarr_url(u)?;
        }
        if let Some(u) = &p.lidarr_away_url {
            self.lidarr_away_url = lidarr_url(u)?;
        }
        set(&mut self.show_missing_releases, p.show_missing_releases);
        if let Some(f) = &p.lidarr_staging_folder {
            self.lidarr_staging_folder = staging_folder(f)?;
        }
        set(&mut self.upgrades_ask, p.upgrades_ask);
        set(&mut self.better_copies, p.better_copies);
        set(&mut self.better_copies_aim, p.better_copies_aim);
        set(&mut self.lidarr_scan_after_import, p.lidarr_scan_after_import);
        set(&mut self.lidarr_free_staging, p.lidarr_free_staging);
        if let Some(v) = p.lidarr_practice_until {
            self.lidarr_practice_until = v.max(-1);
        }
        if let Some(prefix) = &p.upgrade_official_prefix {
            let prefix = prefix.trim();
            if prefix.chars().count() > 60 || prefix.chars().any(char::is_control) {
                return Err(AppError::Invalid("Keep the official note prefix short, on one line.".into()));
            }
            self.upgrade_official_prefix = if prefix.is_empty() { "Official".into() } else { prefix.to_string() };
        }
        if let Some(name) = &p.computer_name {
            let name = name.trim();
            if name.chars().count() > COMPUTER_NAME_MAX {
                return Err(AppError::Invalid("Computer names can be up to 60 characters.".into()));
            }
            self.computer_name = name.to_string();
        }
        if let Some(name) = &p.playlist_new_name {
            let name = name.trim();
            if name.chars().count() > crate::db::playlists::TITLE_MAX {
                return Err(AppError::Invalid("Playlist names can be up to 100 characters.".into()));
            }
            self.playlist_new_name = name.to_string();
        }
        if let Some(ids) = &p.import_sources {
            // Known sources only, each once, in the order they're listed.
            self.import_sources =
                crate::import::sources::SOURCES.iter().map(|s| s.id).filter(|id| ids.iter().any(|x| x == id)).map(String::from).collect();
        }
        set(&mut self.streaming_recheck, p.streaming_recheck);
        set(&mut self.streaming_liked, p.streaming_liked);
        set(&mut self.streaming_playlists, p.streaming_playlists);
        set(&mut self.streaming_albums, p.streaming_albums);
        set(&mut self.streaming_follows, p.streaming_follows);
        set(&mut self.streaming_remove, p.streaming_remove);
        set(&mut self.show_played_a_lot, p.show_played_a_lot);
        set(&mut self.played_min_plays, p.played_min_plays);
        set(&mut self.played_skip_sleep, p.played_skip_sleep);
        if let Some(period) = &p.played_period {
            if crate::import::played::Period::parse(period).is_none() {
                return Err(AppError::Invalid("Pick all time, the last year or the last 90 days.".into()));
            }
            self.played_period = period.clone();
        }
        set(&mut self.bring_in, p.bring_in);
        if let Some(w) = &p.bring_in_waves {
            self.bring_in_waves = crate::lidarr::waves::clean_waves(w)?;
        }
        set(&mut self.bring_in_per_day, p.bring_in_per_day);
        set(&mut self.bring_in_min_free_gb, p.bring_in_min_free_gb);
        set(&mut self.bring_in_max_queue, p.bring_in_max_queue);
        set(&mut self.bring_like_arrivals, p.bring_like_arrivals);
        set(&mut self.bring_fill_playlists, p.bring_fill_playlists);
        set(&mut self.bring_get_new, p.bring_get_new);
        eqprofile::apply_patch(self, p)?;
        self.clamp();
        Ok(())
    }

    /// Keep ranged values in range (also fixes hand-edited stored values).
    fn clamp(&mut self) {
        self.played_min_plays = self.played_min_plays.clamp(crate::import::played::MIN_PLAYS_LOW, crate::import::played::MIN_PLAYS_HIGH);
        if crate::import::played::Period::parse(&self.played_period).is_none() {
            self.played_period = "all".into();
        }
        self.bring_in_per_day = self.bring_in_per_day.clamp(1, crate::lidarr::waves::MAX_PER_DAY);
        self.bring_in_min_free_gb = self.bring_in_min_free_gb.min(100_000);
        self.bring_in_max_queue = self.bring_in_max_queue.clamp(1, 1_000);
        if crate::lidarr::waves::clean_waves(&self.bring_in_waves).is_err() {
            self.bring_in_waves = crate::lidarr::waves::DEFAULT_WAVES.to_vec();
        }
        self.precache_count = self.precache_count.clamp(PRECACHE_MIN, PRECACHE_MAX);
        self.console_tree = self.console_tree.clamp(CONSOLE_TREE_MIN, CONSOLE_TREE_MAX);
        self.console_details = self.console_details.clamp(CONSOLE_DETAILS_MIN, CONSOLE_DETAILS_MAX);
        if clean_console_columns(&self.console_columns).is_err() {
            self.console_columns = CONSOLE_DEFAULT_COLUMNS.iter().map(|c| c.to_string()).collect();
        }
        if !console_sort_ok(&self.console_sort) {
            self.console_sort.clear();
        }
        self.art_cache_mb = self.art_cache_mb.clamp(ART_CACHE_MIN_MB, ART_CACHE_MAX_MB);
        self.download_limit_gb = self.download_limit_gb.clamp(downloads::LIMIT_MIN_GB, downloads::LIMIT_MAX_GB);
        if !DAYLIST_HOURS.contains(&self.daylist_hours) {
            self.daylist_hours = 3;
        }
        if !REQUEST_LIMIT_CHOICES.contains(&self.request_weekly_limit) {
            self.request_weekly_limit = 20;
        }
        self.request_rules = tidy_request_rules(&self.request_rules);
        if !crate::doctor::COVER_PX_CHOICES.contains(&self.doctor_cover_px) {
            self.doctor_cover_px = crate::doctor::DEFAULT_COVER_PX;
        }
        if !SUBSONIC_CHECK_CHOICES.contains(&self.subsonic_check_minutes) {
            self.subsonic_check_minutes = crate::subsonic::manager::DEFAULT_POLL_MINUTES;
        }
        if !crate::radar::CAP_CHOICES.contains(&self.auto_request_cap) {
            self.auto_request_cap = crate::radar::DEFAULT_CAP;
        }
        // A hand-edited accent or theme falls back rather than reaching the UI.
        self.accent = crate::themes::accent_value(&self.accent).unwrap_or_else(|| "ivory".into());
        if self.theme_file.as_ref().is_some_and(|t| crate::themes::check(t).is_err()) {
            self.theme_file = None;
        }
        if crate::themes::layout_problem(&self.layout).is_some() {
            self.layout = crate::themes::Layout::default();
        }
        eqprofile::clamp(self);
    }

    /// Crossfade, leveling, EQ and limiter for the player.
    pub fn dsp(&self) -> crate::audio::dsp::DspSettings {
        eqprofile::dsp(self)
    }

    /// The crossfade length Automix's plain fades use (0: its own default).
    pub fn automix_fade_ms(&self) -> u64 {
        match self.crossfade {
            crate::audio::dsp::CrossfadeMode::Fixed => self.crossfade_seconds as u64 * 1000,
            _ => 0,
        }
    }

    /// What the player needs for Automix.
    pub fn automix_options(&self) -> crate::audio::automix::AutomixOptions {
        crate::audio::automix::AutomixOptions {
            on: self.automix,
            reach: self.automix_where,
            feel: self.automix_style,
            fade_ms: self.automix_fade_ms(),
        }
    }

    /// The lowest Plex rating that counts as liked.
    pub fn liked_min_rating(&self) -> f64 {
        self.liked_means.min_rating()
    }

    pub fn art_cache_bytes(&self) -> u64 {
        self.art_cache_mb as u64 * MB
    }

    pub fn platform(&self) -> PlatformSettings {
        PlatformSettings {
            media_keys: self.media_keys,
            media_session: self.media_session,
            close_to_tray: self.close_to_tray,
            launch_at_login: self.launch_at_login,
            go_offline: self.go_offline,
            widget_song: self.phone_widget_song,
            car_words: self.carplay_words,
        }
    }

    /// What shapes the mixes.
    pub fn mix_options(&self) -> crate::mixes::MixOptions {
        crate::mixes::MixOptions {
            variety: self.mix_variety,
            exclude_artists: self.mix_exclude_artists.clone(),
            exclude_genres: self.mix_exclude_genres.clone(),
            exclude_albums: self.mix_exclude_albums.clone(),
            include_unreleased: self.mix_unreleased,
            daylist_hours: self.daylist_hours,
            tag_view: self.tag_view(),
            liked_min: self.liked_min_rating(),
            // The mix service adds the hidden songs and artists itself.
            hidden: Default::default(),
        }
    }

    /// How file tags shape lists and play contexts.
    /// What identifying by sound follows: on only while not offline.
    pub fn sound_id_options(&self) -> crate::soundid::Options {
        crate::soundid::Options { on: self.identify_by_sound && !self.go_offline, scope: self.sound_id_scope }
    }

    pub fn doctor_options(&self) -> crate::doctor::Options {
        crate::doctor::Options { on: self.library_doctor, checks: self.doctor_checks, cover_px: self.doctor_cover_px }
    }

    /// What the tag editor follows: the music folder, once it's set.
    pub fn tag_edit_options(&self) -> crate::tagedit::editor::Options {
        let mapping = (!self.music_folder.trim().is_empty() && !self.music_folder_server.trim().is_empty()).then(|| {
            crate::tagedit::paths::Mapping { server: self.music_folder_server.clone(), local: self.music_folder.clone() }
        });
        crate::tagedit::editor::Options { mapping, rescan: self.rescan_after_tag_edit }
    }

    /// Where file release statuses are read from.
    pub fn release_status_config(&self) -> crate::tags::provenance::Config {
        crate::tags::provenance::Config::new(&self.release_status_tag, &self.release_status_values)
    }

    pub fn tag_view(&self) -> crate::tags::TagView {
        crate::tags::TagView {
            group_editions: self.group_editions,
            show_edits: self.show_fan_edits,
            filter_explicit: self.explicit_content == ExplicitContent::Filtered,
        }
    }

    /// What the download queue follows.
    pub fn download_prefs(&self) -> downloads::Prefs {
        downloads::Prefs {
            quality: self.download_quality,
            limit_bytes: self.download_limit_gb as u64 * 1024 * MB,
            home_only: self.download_home_only,
            offline: self.go_offline,
        }
    }

    /// The downloads folder: the chosen one, or `default`.
    pub fn download_dir(&self, default: &std::path::Path) -> std::path::PathBuf {
        if self.download_folder.trim().is_empty() {
            default.to_path_buf()
        } else {
            std::path::PathBuf::from(&self.download_folder)
        }
    }

    /// What the sync engine follows. On with no folder chosen counts as off.
    pub fn sync_config(&self) -> crate::sync::engine::SyncConfig {
        let folder = self.sync_folder.trim();
        crate::sync::engine::SyncConfig {
            enabled: self.sync_enabled && !folder.is_empty(),
            folder: (!folder.is_empty()).then(|| std::path::PathBuf::from(folder)),
            groups: crate::sync::engine::Groups {
                settings: self.sync_settings,
                library: self.sync_library,
                follows: self.sync_follows,
                lyrics: self.sync_lyrics,
                diary: self.keep_diary && self.sync_diary,
                looks: self.sync_looks,
                downloads: self.sync_downloads,
                plays: self.sync_plays,
            },
        }
    }

    pub fn discord(&self) -> DiscordSettings {
        DiscordSettings {
            // Go offline hides the status too.
            enabled: self.discord_status && !self.go_offline,
            show_unreleased: self.discord_show_unreleased,
            unreleased_art: self.discord_unreleased_art,
            clear_on_pause: self.discord_clear_on_pause,
            find_song: self.discord_find_song,
            cover_archive: self.discord_cover_archive,
            upload_art: self.discord_upload_art,
            upload_covers: self.discord_upload_covers,
            cover_host: self.discord_cover_host,
            status_line: self.discord_status_line,
            private_session: self.private_session,
            listen_along: self.discord_listen_along,
        }
    }
}

/// Where the stored settings are copied, as they were, when some of them
/// couldn't be read.
pub const UNREADABLE_KEY: &str = "app.settings.unreadable";

/// Set once a phone has had the switches that now start on there.
const PHONE_DEFAULTS_KEY: &str = "app.settings.phoneDefaults1";

/// A phone saved before showing itself and LRCLIB lyrics started on gets
/// them once (its stored false came from saving every field, not a
/// choice). Later changes by the user stick.
fn phone_defaults_once(db: &DbHandle, s: &mut Settings, had_saved: bool) {
    match db.read(|c| kv_get(c, PHONE_DEFAULTS_KEY)) {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(e) => return tracing::warn!("phone defaults not checked: {e}"),
    }
    if had_saved {
        s.show_to_my_devices = true;
        s.lyrics_lrclib = true;
        if let Err(e) = save(db, s) {
            return tracing::warn!("phone defaults not saved: {e}");
        }
    }
    if let Err(e) = db.write(|c| kv_set(c, PHONE_DEFAULTS_KEY, "1")) {
        tracing::warn!("phone defaults not marked: {e}");
    }
}

/// Set once a computer's saved settings had transcription turned on.
const LYRICS_ON_KEY: &str = "app.settings.lyricsWrittenDown1";

/// Computers write down lyrics for songs without them by default. Settings
/// saved before that had it off (it used to be opt-in), so they get it on
/// once; turning it off afterwards sticks.
fn lyrics_on_once(db: &DbHandle, s: &mut Settings, had_saved: bool) {
    match db.read(|c| kv_get(c, LYRICS_ON_KEY)) {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(e) => return tracing::warn!("lyrics default not checked: {e}"),
    }
    // Marked first: if the mark can't be kept, the setting is left as it is,
    // so someone who turns it off later is never overridden.
    if let Err(e) = db.write(|c| kv_set(c, LYRICS_ON_KEY, "1")) {
        return tracing::warn!("lyrics default not marked: {e}");
    }
    if had_saved && !s.transcribe_lyrics {
        s.transcribe_lyrics = true;
        if let Err(e) = save(db, s) {
            tracing::warn!("lyrics default not saved: {e}");
        }
    }
}

/// Read settings for showing and following. When the database can't be
/// read this gives the defaults; anything that saves uses [`try_load`],
/// which says so instead, so defaults never overwrite real settings.
pub fn load(db: &DbHandle) -> Settings {
    try_load(db).unwrap_or_else(|e| {
        tracing::warn!("settings not read, using defaults for now: {e}");
        let mut s = Settings::default();
        s.clamp();
        s
    })
}

/// Read settings. A missing value gives the defaults. A value that won't
/// read whole keeps every field that reads on its own (the rest take their
/// defaults) and is copied to [`UNREADABLE_KEY`] first. Fails only when
/// the database itself can't be read.
pub fn try_load(db: &DbHandle) -> AppResult<Settings> {
    let raw = db.read(|c| kv_get(c, KEY))?;
    let had_saved = raw.is_some();
    let mut s = match raw.as_deref().map(parse_stored) {
        None => Settings::default(),
        Some((s, None)) => s,
        Some((s, Some(bad))) => {
            tracing::warn!(fields = %bad, "some settings couldn't be read; they are back to their defaults");
            let raw = raw.unwrap_or_default();
            let kept = db
                .write(|c| {
                    if kv_get(c, UNREADABLE_KEY)?.as_deref() != Some(raw.as_str()) {
                        kv_set(c, UNREADABLE_KEY, &raw)?;
                    }
                    Ok(())
                });
            if let Err(e) = kept {
                tracing::warn!("unreadable settings not copied aside: {e}");
            }
            s
        }
    };
    if cfg!(mobile) {
        phone_defaults_once(db, &mut s, had_saved);
    } else {
        lyrics_on_once(db, &mut s, had_saved);
    }
    s.clamp();
    // Ids saved before they carried their server (crate::sid).
    for ids in [&mut s.mix_exclude_artists, &mut s.mix_exclude_albums] {
        *ids = crate::sid::resolve_all(ids);
    }
    Ok(s)
}

/// Stored settings JSON to settings, and the fields left at their defaults
/// because they didn't read (None when everything read).
fn parse_stored(raw: &str) -> (Settings, Option<String>) {
    let v = match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v) => migrate_better_copies(migrate_unreleased(migrate_names(v))),
        Err(e) => return (Settings::default(), Some(format!("(not JSON: {e})"))),
    };
    if let Ok(s) = serde_json::from_value::<Settings>(v.clone()) {
        return (s, None);
    }
    let serde_json::Value::Object(stored) = v else {
        return (Settings::default(), Some("(not an object)".into()));
    };
    // One field at a time (missing fields take their defaults); a field
    // that breaks the read is left out, so it keeps its default.
    let mut merged = serde_json::Map::new();
    let mut bad = Vec::new();
    for (k, val) in stored {
        merged.insert(k.clone(), val);
        if serde_json::from_value::<Settings>(serde_json::Value::Object(merged.clone())).is_err() {
            merged.remove(&k);
            bad.push(k);
        }
    }
    let s = serde_json::from_value(serde_json::Value::Object(merged)).unwrap_or_default();
    (s, Some(bad.join(", ")))
}

/// Settings saved under an earlier name keep their value under the new one.
pub fn migrate_names(mut v: serde_json::Value) -> serde_json::Value {
    const RENAMED: &[(&str, &str)] = &[("discordUploadCatbox", "discordUploadCovers"), ("monthlyStatsOnProfile", "monthlyStats")];
    if let Some(o) = v.as_object_mut() {
        for (old, new) in RENAMED {
            if let Some(val) = o.remove(*old)
                && !o.contains_key(*new)
            {
                o.insert((*new).to_owned(), val);
            }
        }
    }
    v
}

/// Each feature's own "unreleased" switch, and whether on means it shares.
const UNRELEASED_SWITCHES: &[(&str, bool)] = &[
    ("discordShowUnreleased", true),
    ("discordUnreleasedArt", true),
    ("mixUnreleased", true),
    ("scrobbleUnreleased", true),
    ("listenHideUnreleased", false),
    ("shareUnreleased", true),
    ("shareTranscriptionsUnreleased", true),
];

/// Settings saved before "Share unreleased music" get the rule their own
/// switches already make: Always when every one shares, Never when none
/// does, otherwise Ask each time. The switches themselves stay as they are.
pub fn migrate_unreleased(mut v: serde_json::Value) -> serde_json::Value {
    let Some(o) = v.as_object_mut() else { return v };
    if o.contains_key("unreleasedSharing") {
        return v;
    }
    let defaults = serde_json::to_value(Settings::default()).unwrap_or_default();
    let shares: Vec<bool> = UNRELEASED_SWITCHES
        .iter()
        .map(|(k, on_shares)| {
            let on = o.get(*k).or_else(|| defaults.get(*k)).and_then(serde_json::Value::as_bool).unwrap_or(false);
            on == *on_shares
        })
        .collect();
    let rule = if shares.iter().all(|x| *x) {
        "always"
    } else if shares.iter().all(|x| !*x) {
        "never"
    } else {
        "ask"
    };
    o.insert("unreleasedSharing".to_owned(), serde_json::Value::from(rule));
    v
}

/// Settings saved before better copies came by themselves: swaps no
/// longer ask first (the first week of better copies only lists them).
pub fn migrate_better_copies(mut v: serde_json::Value) -> serde_json::Value {
    let Some(o) = v.as_object_mut() else { return v };
    if o.contains_key("betterCopies") {
        return v;
    }
    o.insert("betterCopies".to_owned(), serde_json::Value::Bool(true));
    o.insert("upgradesAsk".to_owned(), serde_json::Value::Bool(false));
    v
}

pub fn save(db: &DbHandle, s: &Settings) -> AppResult<()> {
    let json = serde_json::to_string(s).map_err(|e| AppError::Internal(e.to_string()))?;
    db.write(|c| kv_set(c, KEY, &json))
}

/// The parts of the core that read settings directly (no player round trip).
#[derive(Clone, Default)]
pub struct Live {
    pub tracking: TrackingSettings,
    pub streams: Arc<StreamPrefs>,
    /// The art cache size the disk monitor returns to after trimming.
    pub art_cap: Arc<AtomicU64>,
    pub art: Option<ArtCache>,
    /// Media controls, tray and launch at login.
    pub platform: Switches,
    /// Desktop notification on track change.
    pub notify_track_change: Arc<AtomicBool>,
    /// Update by itself (the updater reads it).
    pub auto_update: Arc<AtomicBool>,
    /// Which artist info sources are on.
    pub artist_info: crate::artistinfo::Switches,
    /// Listen on: players in the picker, Platter as a player, stop on move.
    pub remote: crate::remote::RemoteSwitches,
    /// Public links for released music in the Share menus.
    pub share_public_links: Arc<AtomicBool>,
    /// Discord status.
    pub discord: DiscordSwitches,
    /// Lyrics from LRCLIB when Plex has none.
    pub lyrics_lrclib: Arc<AtomicBool>,
    /// The user's own lyrics ahead of Plex's.
    pub lyrics_prefer_own: Arc<AtomicBool>,
    /// Show lyrics transcribed on this computer.
    pub lyrics_show_auto: Arc<AtomicBool>,
    /// Transcriptions travel to the user's other devices.
    pub sync_transcriptions: Arc<AtomicBool>,
    /// Live versions keep borrowed lyric timing.
    pub lyrics_live_timing: Arc<AtomicBool>,
    /// Check lyrics against the song.
    pub lyrics_check_audio: Arc<AtomicBool>,
    /// Fix checked lyrics' timing.
    pub lyrics_fix_timing: Arc<AtomicBool>,
    /// Other versions take the released version's lyrics.
    pub lyrics_released_ok: Arc<AtomicBool>,
    /// Look for official lyrics before transcribing.
    pub lyrics_official_first: Arc<AtomicBool>,
    /// The file tag scan, once it exists (it starts after settings load).
    pub tag_scanner: Arc<parking_lot::Mutex<Option<crate::tags::scan::TagScanner>>>,
    /// Lyrics transcription, once it exists.
    pub transcriber: Arc<parking_lot::Mutex<Option<crate::lyrics::transcribe::Transcriber>>>,
    /// The download queue, once it exists.
    pub downloads: Arc<parking_lot::Mutex<Option<downloads::Downloads>>>,
    /// The Plex connection (Go offline stops it).
    pub plex: Option<crate::plex::PlexState>,
    /// The music servers (their libraries sync with the Plex ones).
    pub backends: Option<crate::backend::Backends>,
    /// The mix engine, once it exists.
    pub mixes: Arc<parking_lot::Mutex<Option<crate::mixes::MixService>>>,
    /// Friend activity, What's New and listening sessions.
    pub social: crate::social::SocialSwitches,
    /// The sync file settings the sync engine follows.
    pub sync: crate::sync::engine::ConfigSwitch,
    /// Keep my devices in sync.
    pub device_sync: Arc<AtomicBool>,
    /// Sync when I'm away from home (through the relay).
    pub device_sync_away: Arc<AtomicBool>,
    /// Send big things only on Wi-Fi.
    pub device_sync_wifi_only: Arc<AtomicBool>,
    /// Let my other devices use Lidarr through this computer.
    pub home_side_lidarr: Arc<AtomicBool>,
    /// Scrobbling.
    pub scrobble: crate::scrobble::ScrobbleSwitches,
    /// The now-playing feed for widgets.
    pub feed: crate::feed::FeedSwitch,
    /// The Stream Deck control API.
    pub deck: crate::feed::deck::DeckSwitch,
    /// Minutes between Subsonic change checks.
    pub subsonic_check_minutes: Arc<std::sync::atomic::AtomicU32>,
    /// Keep the queue on servers that hold one.
    pub save_queue_on_server: Arc<AtomicBool>,
    /// Sleeve notes: shown, and looked up online.
    pub sleeve: crate::sleeve::service::SleeveSwitches,
    /// The listening diary: kept, and filled on its own.
    pub diary: crate::diary::DiarySwitches,
}

/// Push settings to the tracker, stream requests, Popular and the art cache.
pub fn publish(s: &Settings, live: &Live, db: &DbHandle) {
    // Go offline turns off everything that reaches out to the network.
    let on = !s.go_offline;
    if let Some(plex) = &live.plex {
        plex.set_offline_by_choice(s.go_offline);
    }
    if let Some(d) = live.downloads.lock().as_ref() {
        d.set_prefs(s.download_prefs());
    }
    live.tracking.private_session.store(s.private_session, Ordering::Relaxed);
    live.tracking.report_plays.store(s.report_plays, Ordering::Relaxed);
    live.subsonic_check_minutes.store(s.subsonic_check_minutes, Ordering::Relaxed);
    live.save_queue_on_server.store(s.save_queue_on_server, Ordering::Relaxed);
    live.tracking.share_activity.store(s.share_activity, Ordering::Relaxed);
    {
        let so = &live.social;
        so.show_activity.store(s.show_friend_activity && on, Ordering::Relaxed);
        so.whats_new.store(s.whats_new_announcements, Ordering::Relaxed);
        so.notify_releases.store(s.notify_new_releases, Ordering::Relaxed);
        so.listen.guests_control.store(s.listen_guests_control, Ordering::Relaxed);
        *so.listen.relay.write() = s.listen_relay.clone();
        so.listen.invite_hours.store(s.listen_invite_hours, Ordering::Relaxed);
        *so.listen.name.write() = s.listen_name.clone();
        so.listen.hide_unreleased.store(s.listen_hide_unreleased, Ordering::Relaxed);
        so.sharing.offer.store(s.share_offer_server, Ordering::Relaxed);
        *so.sharing.default_libraries.write() = s.share_default_libraries.clone();
        so.sharing.hide_unreleased.store(s.share_hide_unreleased, Ordering::Relaxed);
        so.sharing.allow_downloads.store(s.share_allow_downloads, Ordering::Relaxed);
        so.sharing.accept_in_app.store(s.share_accept_invites, Ordering::Relaxed);
        so.private_session.store(s.private_session, Ordering::Relaxed);
        so.circle.playlists.store(s.collab_playlists, Ordering::Relaxed);
        so.circle.blends.store(s.blends, Ordering::Relaxed);
        so.circle.share_unreleased.store(s.share_unreleased, Ordering::Relaxed);
    }
    {
        let sc = &live.scrobble;
        sc.lastfm.store(s.scrobble_lastfm, Ordering::Relaxed);
        sc.listenbrainz.store(s.scrobble_listenbrainz, Ordering::Relaxed);
        sc.unreleased.store(s.scrobble_unreleased, Ordering::Relaxed);
        sc.private_session.store(s.private_session, Ordering::Relaxed);
    }
    live.feed.set(crate::feed::FeedConfig {
        enabled: s.now_playing_feed,
        port: s.now_playing_feed_port,
        private_session: s.private_session,
    });
    live.deck.set(crate::feed::deck::DeckConfig {
        enabled: s.allow_stream_deck,
        private_session: s.private_session,
        automation: s.allow_automation,
    });
    live.streams.set(s.quality_home.kbps(), s.quality_away.kbps());
    // The phone's own choice for away from home (mostly mobile data).
    live.streams.set_phone_away(cfg!(target_os = "ios").then_some(s.phone_mobile_quality));
    live.streams.set_eases(s.ease_on_weak_signal);
    live.notify_track_change.store(s.notify_track_change, Ordering::Relaxed);
    live.auto_update.store(s.update_by_itself, Ordering::Relaxed);
    live.share_public_links.store(s.share_public_links && on, Ordering::Relaxed);
    live.lyrics_lrclib.store(s.lyrics_lrclib && on, Ordering::Relaxed);
    crate::explicit::set_enabled(s.explicit_lookup && on);
    live.sleeve.show.store(s.show_sleeve_notes, Ordering::Relaxed);
    live.diary.on.store(s.keep_diary, Ordering::Relaxed);
    live.diary.auto.store(s.keep_diary && s.diary_auto, Ordering::Relaxed);
    live.sleeve.online.store(s.show_sleeve_notes && s.sleeve_lookups && on, Ordering::Relaxed);
    live.lyrics_prefer_own.store(s.lyrics_prefer_own, Ordering::Relaxed);
    live.lyrics_show_auto.store(s.show_auto_lyrics, Ordering::Relaxed);
    live.sync_transcriptions.store(s.sync_transcriptions, Ordering::Relaxed);
    live.lyrics_live_timing.store(s.lyrics_live_timing, Ordering::Relaxed);
    live.lyrics_check_audio.store(s.lyrics_check_audio, Ordering::Relaxed);
    live.lyrics_fix_timing.store(s.lyrics_fix_timing, Ordering::Relaxed);
    live.lyrics_released_ok.store(s.lyrics_released_for_versions, Ordering::Relaxed);
    live.lyrics_official_first.store(s.lyrics_official_first, Ordering::Relaxed);
    if let Some(t) = live.transcriber.lock().as_ref() {
        t.set_gpu(s.transcribe_gpu);
        t.set_second(s.transcribe_twice);
        t.set_options(s.transcribe_lyrics, s.transcribe_model);
        t.set_pace(s.transcribe_processor, s.transcribe_pause_busy, s.transcribe_faster_away);
    }
    if let Some(m) = live.mixes.lock().as_ref() {
        m.set_options(s.mix_options());
    }
    // Global with no source for it on quietly ranks by plays.
    db.set_popular_source(if s.info_listenbrainz || s.info_lastfm { s.popular_source } else { PopularSource::MyPlays });
    db.set_link_featured(s.link_featured);
    db.set_search_typos(s.search_typos);
    db.set_server_view(crate::db::merge::ServerView::parse(&s.server_view));
    if let Some(plex) = &live.plex {
        let plex_extras = crate::libraries::extra_libraries(plex, &s.libraries);
        match &live.backends {
            Some(b) => {
                b.set_plex_extras(plex_extras);
                db.set_extra_libraries(b.extra_libraries());
            }
            None => db.set_extra_libraries(plex_extras),
        }
    }
    {
        use crate::artistinfo::InfoSource as Src;
        let ai = &live.artist_info;
        ai.set(Src::Wikipedia, s.info_wikipedia && on);
        ai.set(Src::Lastfm, s.info_lastfm && on);
        ai.set(Src::Fanart, s.info_fanart && on);
        ai.set(Src::Audiodb, s.info_audiodb && on);
        ai.set(Src::Listenbrainz, s.info_listenbrainz && on);
        ai.set(Src::Musicbrainz, s.info_musicbrainz && on);
        ai.set(Src::ListenbrainzStats, s.info_listenbrainz_stats && on);
    }
    live.platform.set(s.platform());
    live.sync.set(s.sync_config());
    live.device_sync.store(s.device_sync, Ordering::Relaxed);
    live.device_sync_away.store(s.device_sync_away, Ordering::Relaxed);
    live.device_sync_wifi_only.store(s.device_sync_wifi_only, Ordering::Relaxed);
    live.home_side_lidarr.store(s.home_side_lidarr, Ordering::Relaxed);
    live.discord.set(s.discord());
    db.set_tag_view(s.tag_view());
    crate::db::release::set_count_unmatched(s.count_unmatched_unreleased);
    // Stored answers keep counting while offline; only new lookups stop.
    crate::db::release::set_use_musicbrainz(s.check_unmatched_musicbrainz && s.info_musicbrainz);
    crate::db::release::set_folder_keywords(s.archive_folder_keywords.clone());
    // Stored statuses follow what feeds the rule.
    crate::archive::refresh_soon(db);
    crate::doctor::set_options(s.doctor_options());
    crate::playhistory::follow_settings(db, s);
    crate::soundid::set_options(s.sound_id_options());
    crate::analysis::set_enabled(s.automix);
    crate::tagedit::publish(s.tag_edit_options());
    // File statuses follow the status tag and values; a new tag name means
    // reading the files again.
    let statuses = crate::tags::provenance::set_config(s.release_status_config());
    if let Some(scan) = live.tag_scanner.lock().as_ref() {
        scan.set_enabled(s.read_file_tags);
        if statuses {
            scan.restatus();
        }
    } else if statuses {
        crate::tags::store::restatus_soon(db);
    }
    live.remote.set(s.show_plex_players && on, s.move_stops_old_device, s.act_as_plex_player && on);
    live.remote.set_show_cast(s.show_cast_devices && on);
    live.remote.set_show_dlna(s.show_dlna_devices && on);
    live.remote.set_peer(s.show_to_my_devices && on, &s.computer_name, s.show_airplay_locked);
    let cap = s.art_cache_bytes();
    let old = live.art_cap.swap(cap, Ordering::Relaxed);
    if let Some(art) = &live.art
        && (old != cap || art.cap() > cap)
        && let Err(e) = art.set_cap(cap)
    {
        tracing::warn!("art cache resize failed: {e}");
    }
}

/// Managed state for the settings commands.
#[derive(Clone)]
pub struct SettingsState {
    db: DbHandle,
    live: Live,
    lock: Arc<tokio::sync::Mutex<()>>,
    /// Synced settings go here after every save (once attached).
    sync: Arc<parking_lot::Mutex<Option<crate::sync::SyncStore>>>,
}

impl SettingsState {
    /// Load stored settings and publish them.
    pub fn new(db: DbHandle, live: Live) -> Self {
        publish(&load(&db), &live, &db);
        Self { db, live, lock: Default::default(), sync: Default::default() }
    }

    pub fn db(&self) -> &DbHandle {
        &self.db
    }

    /// Send synced settings through the sync store from now on. Existing
    /// choices are seeded the first time.
    pub async fn attach_sync(&self, store: crate::sync::SyncStore) -> AppResult<()> {
        let s = self.get().await?;
        store
            .run(move |st| {
                crate::sync::settings::seed(st, &s)?;
                crate::sync::settings::push(st, &s)
            })
            .await?;
        *self.sync.lock() = Some(store);
        Ok(())
    }

    /// The sync settings as they are now.
    pub fn live(&self) -> &Live {
        &self.live
    }

    async fn push_synced(&self, s: &Settings) {
        let Some(store) = self.sync.lock().clone() else { return };
        let s = s.clone();
        if let Err(e) = store.run(move |st| crate::sync::settings::push(st, &s)).await {
            tracing::warn!("synced settings not stored: {e}");
        }
    }

    pub async fn get(&self) -> AppResult<Settings> {
        let db = self.db.clone();
        // Saves start from this, so a read error stops them.
        tokio::task::spawn_blocking(move || try_load(&db))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
    }

    /// Apply a patch, persist it and publish it.
    pub async fn set(&self, patch: SettingsPatch) -> AppResult<Settings> {
        let _guard = self.lock.lock().await;
        let mut s = self.get().await?;
        s.apply(&patch)?;
        let (db, saved) = (self.db.clone(), s.clone());
        tokio::task::spawn_blocking(move || save(&db, &saved))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
        let (live, db) = (self.live.clone(), self.db.clone());
        let published = s.clone();
        // Shrinking the art cache deletes files.
        tokio::task::spawn_blocking(move || publish(&published, &live, &db))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        self.push_synced(&s).await;
        Ok(s)
    }

    /// Change settings with `f` (it returns whether anything changed) and
    /// save them. Returns the settings if they changed.
    pub async fn modify(&self, f: impl FnOnce(&mut Settings) -> AppResult<bool>) -> AppResult<Option<Settings>> {
        let _guard = self.lock.lock().await;
        let mut s = self.get().await?;
        if !f(&mut s)? {
            return Ok(None);
        }
        s.clamp();
        let (db, saved) = (self.db.clone(), s.clone());
        tokio::task::spawn_blocking(move || save(&db, &saved))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
        self.push_synced(&s).await;
        Ok(Some(s))
    }

    /// [`modify`](Self::modify), then publish the result.
    pub async fn modify_and_publish(&self, f: impl FnOnce(&mut Settings) -> AppResult<bool>) -> AppResult<Option<Settings>> {
        let out = self.modify(f).await?;
        if let Some(s) = &out {
            let (live, db, s) = (self.live.clone(), self.db.clone(), s.clone());
            tokio::task::spawn_blocking(move || publish(&s, &live, &db))
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        }
        Ok(out)
    }

    /// Store the chosen output device (None: the system default).
    pub async fn set_output_device(&self, id: Option<String>) -> AppResult<()> {
        let _guard = self.lock.lock().await;
        let mut s = self.get().await?;
        if s.output_device == id {
            return Ok(());
        }
        s.output_device = id;
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || save(&db, &s))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
    }
}

/// Push the player's settings (the ones the patch touched).
async fn apply_to_player(player: &PlayerHandle, s: &Settings, patch: &SettingsPatch) -> AppResult<()> {
    if patch.volume.is_some() {
        player.set_volume(s.volume).await?;
    }
    if patch.shuffle_style.is_some() {
        player.set_shuffle_style(s.shuffle_style).await?;
    }
    if patch.resume_contexts.is_some() {
        player.set_resume_contexts(s.resume_contexts).await?;
    }
    if patch.precache_count.is_some() {
        player.set_precache_count(s.precache_count as usize).await?;
    }
    // Turning the loop handles off clears a loop that's set.
    if patch.touches_dsp() {
        player.set_dsp(s.dsp()).await?;
    }
    if patch.tune_headphones == Some(true) {
        crate::audio::hifi::RETUNE.notify_one();
    }
    if patch.touches_automix() {
        player.set_automix(s.automix_options()).await?;
    }
    if patch.ab_loop_handles == Some(false) {
        player.set_ab_loop(None).await?;
    }
    if patch.queue_end.is_some() {
        player.set_autoplay(s.queue_end == QueueEnd::KeepPlaying).await?;
    }
    // Off takes smart shuffle out of the cycle everywhere (plain shuffle stays).
    if let Some(on) = patch.smart_shuffle {
        player.set_smart_allowed(on).await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn settings_get(
    settings: State<'_, SettingsState>,
    player: State<'_, PlayerHandle>,
) -> AppResult<Settings> {
    let mut s = settings.get().await?;
    // The player owns the live volume.
    if let Ok(p) = player.state().await {
        s.volume = p.volume;
    }
    Ok(s)
}

/// Integration addresses in a change made on this device's Settings page,
/// with the keychain account whose key may go there.
pub fn typed_addresses(p: &SettingsPatch) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (account, url) in [
        (crate::lidarr::KEY_ACCOUNT, &p.lidarr_url),
        (crate::lidarr::KEY_ACCOUNT, &p.lidarr_away_url),
        (crate::playhistory::tautulli::KEY_ACCOUNT, &p.tautulli_url),
    ] {
        if let Some(u) = url {
            out.push((account, u.clone()));
        }
    }
    out
}

/// The user typed these addresses here, so their keys may go to them.
/// Addresses that arrive from another device never pass through here.
pub fn allow_typed_addresses(db: &DbHandle, typed: &[(&'static str, String)]) {
    for (account, url) in typed {
        if let Err(e) = crate::keyhost::allow(db, account, url) {
            tracing::warn!("key hosts not saved: {e}");
        }
    }
}

#[tauri::command]
pub async fn settings_set(
    settings: State<'_, SettingsState>,
    player: State<'_, PlayerHandle>,
    downloads: State<'_, downloads::Downloads>,
    mixes: State<'_, crate::mixes::MixService>,
    app: AppHandle,
    patch: SettingsPatch,
) -> AppResult<()> {
    let mini = patch.touches_miniplayer();
    let queue_on = patch.miniplayer_queue == Some(true);
    let typed = typed_addresses(&patch);
    apply_patch(&settings, &player, &downloads, &mixes, patch).await?;
    allow_typed_addresses(settings.db(), &typed);
    if mini {
        // The miniplayer has its own window; tell both, and keep it on top or not.
        let s = settings.get().await?;
        crate::platform::miniplayer::settings_changed(&app, &s);
        if queue_on {
            crate::platform::miniplayer::grow_for_queue(&app);
        }
    }
    Ok(())
}

/// A settings change and everything that follows it (Settings page, or
/// synced settings arriving from another device).
pub async fn apply_patch(
    settings: &SettingsState,
    player: &PlayerHandle,
    downloads: &downloads::Downloads,
    mixes: &crate::mixes::MixService,
    patch: SettingsPatch,
) -> AppResult<()> {
    let s = settings.set(patch.clone()).await?;
    // Download Liked Songs is the Liked Songs download itself.
    if let Some(on) = patch.download_liked {
        let key = downloads::ItemKey::new(downloads::ItemKind::Liked, "");
        if on {
            downloads.add(key, "Liked Songs".into(), None).await?;
        } else {
            downloads.remove(key).await?;
        }
    }
    if patch.server_view.is_some()
        && let Some(ev) = settings.db().events()
    {
        // Every list shows another server's music now.
        ev.library_changed();
    }
    if patch.artist_aliases_auto.is_some() {
        // The library shows them as one artist, or two again, right away.
        crate::stats::aliases::rejoin(settings.db()).await;
    }
    if patch.libraries.is_some() {
        // Read the libraries now included; drop the ones left out.
        if let Err(e) = settings.db().start_sync(false) {
            tracing::warn!("library sync not started: {e}");
        }
    }
    if patch.touches_mixes() {
        // Made again in the background; Home hears `mixes://changed`.
        let m = mixes.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = m.ensure_fresh(crate::mixes::service::now_ms()).await {
                tracing::warn!("mixes not made: {e}");
            }
        });
    }
    apply_to_player(player, &s, &patch).await
}

/// Art cache usage for the Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtCacheInfo {
    pub used_bytes: u64,
    pub cap_bytes: u64,
}

/// Delete every cached image. Returns the bytes freed.
pub fn clear_art(art: &ArtCache) -> AppResult<u64> {
    let before = art.size();
    art.clear()?;
    Ok(before.saturating_sub(art.size()))
}

#[tauri::command]
pub async fn art_cache_info(art: State<'_, ArtCache>) -> AppResult<ArtCacheInfo> {
    Ok(ArtCacheInfo { used_bytes: art.size(), cap_bytes: art.cap() })
}

#[tauri::command]
pub async fn art_cache_clear(art: State<'_, ArtCache>) -> AppResult<u64> {
    let art = art.inner().clone();
    tokio::task::spawn_blocking(move || clear_art(&art))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
}

/// Version and licence for the App and About sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub licence: String,
    pub repo_url: String,
    /// "phone" in a phone build (the UI uses its phone layout), else "desktop".
    pub form: &'static str,
}

/// What kind of device this build runs on.
pub const FORM: &str = if cfg!(mobile) { "phone" } else { "desktop" };

#[tauri::command]
pub async fn app_info(app: AppHandle) -> AppResult<AppInfo> {
    Ok(AppInfo {
        version: app.package_info().version.to_string(),
        licence: LICENCE.into(),
        repo_url: REPO_URL.into(),
        form: FORM,
    })
}

/// Open the project page in the default browser.
#[tauri::command]
pub async fn open_project_page(app: AppHandle) -> AppResult<()> {
    app.opener()
        .open_url(REPO_URL, None::<&str>)
        .map_err(|e| AppError::Internal(format!("open browser: {e}")))
}

/// Whether a help page may open this link: only pages of the project
/// itself (the help pages link nowhere else; a test checks).
pub fn help_link_allowed(url: &str) -> bool {
    url.strip_prefix(REPO_URL).is_some_and(|rest| rest.starts_with('/') && !rest.contains(char::is_whitespace))
}

/// Open a link from a help page in the browser.
#[tauri::command]
pub async fn help_open_link(app: AppHandle, url: String) -> AppResult<()> {
    if !help_link_allowed(&url) {
        return Err(AppError::Invalid("link not allowed".into()));
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| AppError::Internal(format!("open browser: {e}")))
}

// ------------------------------------------------------------------ export and import

/// Settings left out of an exported file: folders and devices that belong to
/// this computer, window positions, and which server's libraries are in use.
/// No setting holds a secret (keys and passwords live in the keychain), so
/// nothing secret can reach the file either (a test checks the names).
pub const NOT_EXPORTED: &[&str] = &[
    "musicFolder",
    "musicFolderServer",
    "downloadFolder",
    "syncFolder",
    "miniplayerBounds",
    "outputDevice",
    "eqLastOutput",
    "lookStepDone",
    "layoutOffered",
    "libraries",
    "serverView",
];

/// What an exported settings file says it is.
const EXPORT_KIND: &str = "platter-settings";
const EXPORT_VERSION: u32 = 1;

/// Every setting worth carrying to another computer, as one JSON document.
pub fn export_value(s: &Settings) -> serde_json::Value {
    let mut v = serde_json::to_value(s).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        // Only what a patch can set (EQ profiles and the like have their own
        // commands and stay here).
        o.retain(|k, val| {
            let mut one = serde_json::Map::new();
            one.insert(k.clone(), val.clone());
            !NOT_EXPORTED.contains(&k.as_str())
                && serde_json::from_value::<SettingsPatch>(serde_json::Value::Object(one)).is_ok_and(|p| p != SettingsPatch::default())
        });
    }
    serde_json::json!({ "kind": EXPORT_KIND, "version": EXPORT_VERSION, "settings": v })
}

/// What an import changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    /// How many settings the file set.
    pub applied: u32,
    /// Settings the file had that this version can't use (unknown or out of range).
    pub skipped: Vec<String>,
}

/// Read an exported file into a patch. Values this version can't read are
/// skipped one by one rather than failing the whole file.
pub fn import_patch(doc: &serde_json::Value) -> AppResult<(SettingsPatch, ImportReport)> {
    let bad = || AppError::Invalid("That file isn't a Platter settings file.".into());
    if doc.get("kind").and_then(|k| k.as_str()) != Some(EXPORT_KIND) {
        return Err(bad());
    }
    let src = doc.get("settings").and_then(|v| v.as_object()).ok_or_else(bad)?;
    let mut keep = serde_json::Map::new();
    let mut report = ImportReport::default();
    for (k, v) in src {
        if NOT_EXPORTED.contains(&k.as_str()) {
            continue;
        }
        let mut one = serde_json::Map::new();
        one.insert(k.clone(), v.clone());
        let ok = serde_json::from_value::<SettingsPatch>(serde_json::Value::Object(one))
            .ok()
            .filter(|p| *p != SettingsPatch::default() && Settings::default().apply(p).is_ok());
        if ok.is_some() {
            keep.insert(k.clone(), v.clone());
            report.applied += 1;
        } else {
            report.skipped.push(k.clone());
        }
    }
    let patch = serde_json::from_value(serde_json::Value::Object(keep)).map_err(|_| bad())?;
    Ok((patch, report))
}

/// The settings a new install starts with (for Reset this section).
#[tauri::command]
pub async fn settings_defaults() -> AppResult<Settings> {
    Ok(Settings::default())
}

/// Save every setting to a file the user picks. None when they cancel.
#[tauri::command]
pub async fn settings_export(app: AppHandle, settings: State<'_, SettingsState>) -> AppResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let s = settings.get().await?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Export settings")
        .set_file_name("Platter settings.json")
        .add_filter("Platter settings", &["json"])
        .save_file(move |p| {
            let _ = tx.send(p);
        });
    let Some(picked) = rx.await.ok().flatten() else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| AppError::Io(format!("file: {e}")))?;
    let text = serde_json::to_string_pretty(&export_value(&s)).map_err(|e| AppError::Internal(e.to_string()))?;
    std::fs::write(&path, text).map_err(|e| AppError::Io(e.to_string()))?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Read settings from a file the user picks and apply them. None when they cancel.
#[tauri::command]
pub async fn settings_import(
    app: AppHandle,
    settings: State<'_, SettingsState>,
    player: State<'_, PlayerHandle>,
    downloads: State<'_, downloads::Downloads>,
    mixes: State<'_, crate::mixes::MixService>,
) -> AppResult<Option<ImportReport>> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Import settings")
        .add_filter("Platter settings", &["json"])
        .pick_file(move |p| {
            let _ = tx.send(p);
        });
    let Some(picked) = rx.await.ok().flatten() else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| AppError::Io(format!("file: {e}")))?;
    let text = std::fs::read_to_string(&path).map_err(|e| AppError::Io(e.to_string()))?;
    let doc: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| AppError::Invalid("That file isn't a Platter settings file.".into()))?;
    let (patch, report) = import_patch(&doc)?;
    let mini = patch.touches_miniplayer();
    apply_patch(&settings, &player, &downloads, &mixes, patch).await?;
    if mini {
        let s = settings.get().await?;
        crate::platform::miniplayer::settings_changed(&app, &s);
    }
    Ok(Some(report))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::source::ArtBytes;
    use crate::db::ArtFetcher;

    fn db() -> (DbHandle, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (DbHandle::open(dir.path().join("s.db")).unwrap(), dir)
    }

    struct NoArt;
    #[async_trait::async_trait]
    impl ArtFetcher for NoArt {
        async fn fetch(&self, _: &str, _: u32, _: u32) -> AppResult<ArtBytes> {
            Err(AppError::NotFound("art".into()))
        }
    }

    fn art(dir: &std::path::Path) -> ArtCache {
        ArtCache::open(dir.join("art"), 2048 * MB, Arc::new(NoArt)).unwrap()
    }

    fn image(n: usize) -> ArtBytes {
        ArtBytes { bytes: vec![7u8; n].into(), content_type: "image/jpeg".into() }
    }

    #[test]
    fn defaults_when_nothing_stored() {
        let (db, _d) = db();
        let s = load(&db);
        assert_eq!(s, Settings::default());
        assert!(s.report_plays);
        assert!(!s.private_session);
        assert_eq!(s.quality_home, StreamQuality::Original);
        assert_eq!(s.quality_away, StreamQuality::Kbps320);
        assert!(s.show_format_badge && s.resume_contexts && s.artwork_colours);
        assert_eq!(s.precache_count, 5);
        assert_eq!(s.popular_source, PopularSource::Global);
        assert_eq!(s.art_cache_mb, 2048);
        assert_eq!(s.reduce_motion, ReduceMotion::System);
        assert!(s.search_suggestions && s.search_typos && s.search_recents);
        assert!(s.media_keys && s.media_session && !s.close_to_tray && !s.launch_at_login);
        assert!(s.ab_loop_handles && s.up_next_line && s.volume_percent);
        assert!(!s.notify_track_change);
        assert!(!s.info_wikipedia && !s.info_lastfm && !s.info_fanart && !s.info_audiodb);
        assert!(!s.info_listenbrainz && s.link_featured);
        assert!(!s.info_musicbrainz && !s.info_listenbrainz_stats);
        assert!(s.playlist_ask_duplicates);
        assert_eq!(s.playlist_new_name, "My playlist #N");
        assert_eq!((s.liked_means, s.like_control_rows), (LikedMeans::Five, LikeControlRows::Hover));
        assert_eq!(s.liked_min_rating(), 10.0);
        assert!(!s.share_public_links);
        assert!(!s.discord_status && s.discord_show_unreleased && s.discord_unreleased_art && s.discord_clear_on_pause);
        assert!(s.discord_find_song && s.discord_cover_archive && !s.discord_upload_art);
        assert_eq!(s.discord_status_line, StatusLine::App);
        assert!(!s.discord_upload_covers);
        assert!(s.show_plex_avatar);
        assert!(s.read_file_tags && s.group_editions && !s.show_fan_edits);
        assert!(s.drag_and_drop);
        // Computers write down lyrics for songs without them; the results show.
        assert_eq!(s.transcribe_lyrics, !cfg!(mobile));
        assert!(s.show_auto_lyrics);
        // Transcriptions sync and the share offer is on (asking every time); unreleased songs aren't offered.
        assert!(s.sync_transcriptions && s.share_transcriptions && !s.share_transcriptions_unreleased);
        // No model picked: the default follows the graphics card; Auto uses it.
        assert_eq!(s.transcribe_model, None);
        assert!(s.transcribe_twice);
        assert_eq!(s.transcribe_gpu, crate::lyrics::transcribe::gpu::GpuMode::Auto);
        assert_eq!(s.transcribe_processor, crate::lyrics::transcribe::pace::ProcessorUse::Light);
        assert!(s.transcribe_pause_busy && s.transcribe_faster_away);
        assert_eq!(s.explicit_content, ExplicitContent::Allowed);
        assert!(s.home_mixes && s.mix_unreleased);
        assert_eq!(s.mix_variety, crate::mixes::Variety::Balanced);
        assert!(s.mix_exclude_artists.is_empty() && s.mix_exclude_genres.is_empty() && s.mix_exclude_albums.is_empty());
        assert_eq!(s.daylist_hours, 3);
        assert_eq!(s.queue_end, QueueEnd::KeepPlaying);
        assert!(s.smart_shuffle, "smart shuffle is in the shuffle cycle");
        assert!(!s.sync_enabled && s.sync_folder.is_empty(), "the sync file is opt-in");
        assert!(s.sync_settings && s.sync_library && s.sync_follows && s.sync_lyrics);
        assert!(!s.power_keys, "keyboard power mode is opt-in");
        assert!(!s.now_playing_feed, "the widget feed is opt-in");
        assert_eq!(s.now_playing_feed_port, 32540);
        assert_eq!(s.hint_key, HintKey::F);
    }

    /// Features that send data off this computer, write to the server or open
    /// a port start off; a guide or Settings turns them on.
    #[test]
    fn help_opens_only_the_project_pages() {
        assert!(help_link_allowed("https://github.com/Silvercyclops999/platter/blob/main/PRIVACY.md"));
        assert!(!help_link_allowed("https://github.com/Silvercyclops999/platter.evil.example/x"));
        assert!(!help_link_allowed("https://example.com/"));
        assert!(!help_link_allowed("file:///etc/passwd"));
    }

    #[test]
    fn risky_features_start_off() {
        let s = Settings::default();
        let v = serde_json::to_value(&s).unwrap();
        for k in [
            // Open a port on this computer.
            "nowPlayingFeed",
            "allowStreamDeck",
            "allowAutomation",
            "actAsPlexPlayer",
            // Write to the server.
            "saveQueueOnServer",
            // Send something to another service or other people.
            "discordStatus",
            "discordUploadArt",
            "discordUploadCovers",
            "shareActivity",
            "sharePublicLinks",
            "fansAlsoLikeCatalogue",
            "homeNewToYou",
            "releaseRadar",
            "checkUnmatchedMusicbrainz",
            "infoWikipedia",
            "infoLastfm",
            "infoFanart",
            "infoAudiodb",
            "infoListenbrainz",
            "infoMusicbrainz",
            "infoListenbrainzStats",
            "identifyBySound",
            "scrobbleLastfm",
            "scrobbleListenbrainz",
            "statsCompare",
            "shareTranscriptionsUnreleased",
            "syncEnabled",
            "notifyNewReleases",
        ] {
            assert_eq!(v[k], serde_json::json!(false), "{k} must start off");
        }
        for k in ["translationService", "lidarrUrl", "tautulliUrl", "listenRelay"] {
            assert_eq!(v[k], serde_json::json!(""), "{k} must start empty");
        }
        // Deliberate exceptions, on from the start:
        // - homeSideLidarr: Let my other devices use Lidarr through this
        //   computer. It answers only the user's own paired devices (same
        //   account, checked hello or signed request), sends nothing to a
        //   third party, keeps the Lidarr key on this computer, and does
        //   nothing until Lidarr is set up here.
        assert_eq!(v["homeSideLidarr"], serde_json::json!(true));
        // - bridgeLyrics, bridgeLidarr: a paired Bridge's work, on once the
        //   user has set up and paired a Bridge (nothing happens without
        //   one). It's the user's own server; nothing goes to anyone else.
        assert_eq!(v["bridgeLyrics"], serde_json::json!(true));
        assert_eq!(v["bridgeLidarr"], serde_json::json!(true));
        assert_eq!(v["bridgeLyricsHours"], serde_json::json!("night"));
        assert!(DEVICE_SETTINGS.contains(&"homeSideLidarr") && !SYNCED_SETTINGS.contains(&"homeSideLidarr"));
        assert_eq!(s.ai_provider, crate::smart::prompt::AiProvider::None);
    }

    #[test]
    fn help_and_guides_start_on_and_sync() {
        let s = Settings::default();
        assert!(s.show_setup_guides && s.show_help_buttons);
        assert!(SYNCED_SETTINGS.contains(&"showSetupGuides") && SYNCED_SETTINGS.contains(&"showHelpButtons"));
        let mut s = s;
        s.apply(&serde_json::from_value(serde_json::json!({ "showSetupGuides": false, "showHelpButtons": false })).unwrap()).unwrap();
        assert!(!s.show_setup_guides && !s.show_help_buttons);
    }

    #[test]
    fn exported_settings_round_trip() {
        let mut s = Settings::default();
        s.apply(
            &serde_json::from_value(serde_json::json!({
                "theme": "light",
                "crossfadeSeconds": 9,
                "mixExcludeGenres": ["Polka"],
                "lidarrUrl": "http://10.0.0.5:8686",
                "showHelpButtons": false,
                "goOffline": true,
            }))
            .unwrap(),
        )
        .unwrap();
        s.music_folder = "/Volumes/Music".into();
        s.download_folder = "/Users/me/Platter downloads".into();
        let doc = export_value(&s);
        let text = serde_json::to_string(&doc).unwrap();
        assert!(!text.contains("/Volumes/Music") && !text.contains("Platter downloads"), "folders stay on this computer");
        let (patch, report) = import_patch(&serde_json::from_str(&text).unwrap()).unwrap();
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        let mut fresh = Settings::default();
        fresh.apply(&patch).unwrap();
        // Everything exported came back, apart from the values only the core keeps.
        let (a, b) = (serde_json::to_value(&fresh).unwrap(), serde_json::to_value(&s).unwrap());
        for (k, v) in doc["settings"].as_object().unwrap() {
            if ["volume"].contains(&k.as_str()) {
                continue;
            }
            let patched = {
                let mut one = serde_json::Map::new();
                one.insert(k.clone(), v.clone());
                serde_json::from_value::<SettingsPatch>(serde_json::Value::Object(one)).unwrap() != SettingsPatch::default()
            };
            if patched {
                assert_eq!(a[k], b[k], "{k} didn't round-trip");
            }
        }
        assert!(fresh.music_folder.is_empty());
    }

    #[test]
    fn imports_skip_what_they_cant_read_and_refuse_other_files() {
        let doc = serde_json::json!({
            "kind": "platter-settings",
            "version": 1,
            "settings": { "theme": "light", "shuffleStyle": "sideways", "noSuchSetting": 1, "musicFolder": "/x" },
        });
        let (p, report) = import_patch(&doc).unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(report.skipped, vec!["noSuchSetting".to_string(), "shuffleStyle".to_string()]);
        let mut s = Settings::default();
        s.apply(&p).unwrap();
        assert_eq!(s.theme, ThemeMode::Light);
        assert!(import_patch(&serde_json::json!({ "settings": {} })).is_err());
        assert!(import_patch(&serde_json::json!({ "kind": "platter-settings" })).is_err());
    }

    /// Keys, tokens and passwords live in the keychain, never in settings, so
    /// an exported file can't carry one.
    #[test]
    fn no_setting_holds_a_secret() {
        let v = serde_json::to_value(Settings::default()).unwrap();
        for k in v.as_object().unwrap().keys() {
            let l = k.to_lowercase();
            let secret = ["token", "password", "secret", "apikey", "clientid"].iter().any(|w| l.contains(w))
                || (l.ends_with("key") && k != "hintKey");
            assert!(!secret, "{k} looks like a secret; keep it in the keychain");
        }
    }

    #[test]
    fn the_feed_follows_its_settings_and_the_private_session() {
        let live = Live::default();
        let (db, _d) = db();
        let mut s = Settings::default();
        publish(&s, &live, &db);
        assert!(!live.feed.get().enabled);
        s.apply(&SettingsPatch { now_playing_feed: Some(true), now_playing_feed_port: Some(40000), private_session: Some(true), ..Default::default() })
            .unwrap();
        publish(&s, &live, &db);
        assert_eq!(live.feed.get(), crate::feed::FeedConfig { enabled: true, port: 40000, private_session: true });
        // Low ports are refused and leave the port alone.
        assert!(s.apply(&SettingsPatch { now_playing_feed_port: Some(80), ..Default::default() }).is_err());
        assert_eq!(s.now_playing_feed_port, 40000);
        // The feed stays on this computer.
        assert!(DEVICE_SETTINGS.contains(&"nowPlayingFeed") && DEVICE_SETTINGS.contains(&"nowPlayingFeedPort"));
    }

    #[test]
    fn stream_deck_is_off_until_allowed_and_stays_on_this_computer() {
        let live = Live::default();
        let (db, _d) = db();
        let mut s = Settings::default();
        assert!(!s.allow_stream_deck, "the Stream Deck control API is opt-in");
        publish(&s, &live, &db);
        assert!(!live.deck.get().enabled);
        s.apply(&SettingsPatch { allow_stream_deck: Some(true), private_session: Some(true), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert_eq!(live.deck.get(), crate::feed::deck::DeckConfig { enabled: true, private_session: true, automation: false });
        s.apply(&SettingsPatch { allow_stream_deck: Some(false), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert!(!live.deck.get().enabled);
        assert!(DEVICE_SETTINGS.contains(&"allowStreamDeck"));
    }

    #[test]
    fn hint_keys_are_the_characters_on_the_wire() {
        for (k, wire) in [(HintKey::F, "f"), (HintKey::H, "h"), (HintKey::Semicolon, ";"), (HintKey::Quote, "'")] {
            assert_eq!(serde_json::to_value(k).unwrap(), serde_json::json!(wire));
        }
        let p: SettingsPatch = serde_json::from_value(serde_json::json!({ "powerKeys": true, "hintKey": ";" })).unwrap();
        let mut s = Settings::default();
        s.apply(&p).unwrap();
        assert!(s.power_keys);
        assert_eq!(s.hint_key, HintKey::Semicolon);
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "hintKey": "x" })).is_err());
    }

    #[test]
    fn every_setting_is_synced_or_this_device_only() {
        let v = serde_json::to_value(Settings::default()).unwrap();
        let names: Vec<&String> = v.as_object().unwrap().keys().collect();
        for n in &names {
            let n = n.as_str();
            let lists = [SYNCED_SETTINGS.contains(&n), DEVICE_SETTINGS.contains(&n), FORM_FACTOR_ONLY.contains(&n)];
            assert_eq!(lists.iter().filter(|x| **x).count(), 1, "{n} must be in exactly one scope list");
        }
        for n in SYNCED_SETTINGS.iter().chain(DEVICE_SETTINGS).chain(FORM_FACTOR_ONLY) {
            assert!(names.iter().any(|x| x == n), "{n} isn't a setting");
        }
        // Every synced setting can be applied as a patch (that's how it arrives).
        for n in SYNCED_SETTINGS {
            let mut one = serde_json::Map::new();
            one.insert(n.to_string(), v[*n].clone());
            let p: SettingsPatch = serde_json::from_value(serde_json::Value::Object(one)).unwrap();
            assert_ne!(p, SettingsPatch::default(), "{n} isn't in SettingsPatch");
        }
        // Folders, the output and the sync settings themselves stay here.
        for n in ["syncFolder", "syncEnabled", "downloadFolder", "computerName", "outputDevice", "eqProfiles"] {
            assert!(DEVICE_SETTINGS.contains(&n));
        }
    }

    #[test]
    fn automix_settings_default_apply_and_follow_the_crossfade_length() {
        use crate::audio::automix::{Feel, Reach};
        let mut s = Settings::default();
        assert!(s.automix, "on by default");
        assert_eq!((s.automix_where, s.automix_style), (Reach::PlaylistsAndMixes, Feel::Smooth));
        assert_eq!(s.automix_fade_ms(), 0, "smart crossfade: Automix's own fade length");
        let p: SettingsPatch = serde_json::from_value(serde_json::json!({
            "automix": false, "automixWhere": "allButAlbums", "automixStyle": "energetic",
            "crossfade": "fixed", "crossfadeSeconds": 9
        }))
        .unwrap();
        assert!(p.touches_automix());
        s.apply(&p).unwrap();
        let o = s.automix_options();
        assert!(!o.on);
        assert_eq!((o.reach, o.feel, o.fade_ms), (Reach::AllButAlbums, Feel::Energetic, 9_000));
        for n in ["automix", "automixWhere", "automixStyle"] {
            assert!(SYNCED_SETTINGS.contains(&n), "{n} is synced");
        }
        let only: SettingsPatch = serde_json::from_value(serde_json::json!({ "leveling": "off" })).unwrap();
        assert!(!only.touches_automix());
    }

    #[test]
    fn sync_config_follows_the_settings() {
        let mut s = Settings::default();
        assert!(!s.sync_config().enabled);
        s.sync_enabled = true;
        assert!(!s.sync_config().enabled, "no folder yet");
        s.sync_folder = "  /tmp/cloud ".into();
        let c = s.sync_config();
        assert!(c.enabled);
        assert_eq!(c.folder, Some(std::path::PathBuf::from("/tmp/cloud")));
        s.sync_lyrics = false;
        assert!(!s.sync_config().groups.lyrics);
    }

    #[test]
    fn mix_settings_apply_and_reach_the_mix_engine() {
        let (db, _d) = db();
        let live = Live::default();
        let mixes = crate::mixes::MixService::new(db.clone());
        *live.mixes.lock() = Some(mixes.clone());
        let mut s = Settings::default();
        s.apply(&SettingsPatch {
            mix_variety: Some(crate::mixes::Variety::Adventurous),
            mix_exclude_genres: Some(vec![" Rock ".into(), "rock".into(), "".into(), "Jazz".into()]),
            mix_exclude_artists: Some(vec!["12".into()]),
            mix_unreleased: Some(false),
            daylist_hours: Some(6),
            queue_end: Some(QueueEnd::Stop),
            explicit_content: Some(ExplicitContent::Filtered),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.mix_exclude_genres, vec!["Rock", "Jazz"], "trimmed, no repeats in any case");
        publish(&s, &live, &db);
        let o = mixes.options();
        assert_eq!(o.variety, crate::mixes::Variety::Adventurous);
        assert_eq!(o.exclude_artists, vec!["12"]);
        assert!(!o.include_unreleased && o.tag_view.filter_explicit);
        assert_eq!(o.daylist_hours, 6);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["queueEnd"], "stop");
        assert_eq!(json["mixVariety"], "adventurous");
        assert!(s.apply(&SettingsPatch { daylist_hours: Some(2), ..Default::default() }).is_err());
        assert!(SettingsPatch { mix_unreleased: Some(true), ..Default::default() }.touches_mixes());
        assert!(!SettingsPatch { home_mixes: Some(false), ..Default::default() }.touches_mixes());
        // Friend activity, What's New, guests adding and the Discord session
        // are on; sharing your activity and new release notifications are off.
        assert!(s.show_friend_activity && !s.share_activity && s.whats_new_announcements);
        assert!(!s.notify_new_releases);
        assert!(s.listen_guests_control && s.discord_listen_along);
        // Unreleased titles go to guests unless the host hides them.
        assert!(!s.listen_hide_unreleased);
        // Sharing: offered, unreleased hidden, no downloads, invites taken
        // here, and no library shared until one is chosen.
        assert!(s.share_offer_server && s.share_hide_unreleased && !s.share_allow_downloads && s.share_accept_invites);
        assert!(s.share_default_libraries.is_empty());
        for k in ["shareOfferServer", "shareDefaultLibraries", "shareHideUnreleased", "shareAllowDownloads", "shareAcceptInvites"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let mut t = s.clone();
        assert!(t.apply(&SettingsPatch { share_default_libraries: Some(vec!["../4".into()]), ..Default::default() }).is_err());
        // Listen along: ntfy.sh, invites good for a day, the Plex name.
        assert!(s.listen_relay.is_empty() && s.listen_name.is_empty());
        assert_eq!(s.listen_invite_hours, 24);
        for bad in ["ftp://relay.example.org", "relay.example.org", "https://user:pw@relay.example.org", "https://relay.example.org/?x=1"] {
            assert!(s.apply(&SettingsPatch { listen_relay: Some(bad.into()), ..Default::default() }).is_err(), "{bad}");
        }
        assert!(s.apply(&SettingsPatch { listen_invite_hours: Some(5), ..Default::default() }).is_err());
        assert!(s.apply(&SettingsPatch { listen_name: Some("x".repeat(41)), ..Default::default() }).is_err());
        s.apply(&SettingsPatch { listen_relay: Some(" ".into()), ..Default::default() }).unwrap();
        assert!(s.listen_relay.is_empty(), "blank goes back to the default relay");
    }

    #[test]
    fn file_tag_settings_reach_the_library_view() {
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        publish(&s, &live, &db);
        assert_eq!(db.tag_view(), crate::tags::TagView::default());
        s.apply(&SettingsPatch {
            explicit_content: Some(ExplicitContent::Filtered),
            show_fan_edits: Some(true),
            group_editions: Some(false),
            ..Default::default()
        })
        .unwrap();
        publish(&s, &live, &db);
        let v = db.tag_view();
        assert!(v.filter_explicit && v.show_edits && !v.group_editions);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["explicitContent"], "filtered");
        assert_eq!(json["readFileTags"], true);
    }

    #[test]
    fn unmatched_albums_setting_reaches_the_unreleased_rule() {
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        assert!(s.count_unmatched_unreleased, "on by default");
        assert!(SYNCED_SETTINGS.contains(&"countUnmatchedUnreleased"));
        publish(&s, &live, &db);
        assert!(crate::db::release::count_unmatched());
        let patch = SettingsPatch { count_unmatched_unreleased: Some(false), ..Default::default() };
        assert!(patch.touches_mixes(), "mixes rebuild with the new rule");
        s.apply(&patch).unwrap();
        publish(&s, &live, &db);
        assert!(!crate::db::release::count_unmatched());
        assert!(!crate::db::release::is_unreleased(None, &[] as &[&str], Some(false), None, None, None));
        assert_eq!(serde_json::to_value(&s).unwrap()["countUnmatchedUnreleased"], false);
        s.apply(&SettingsPatch { count_unmatched_unreleased: Some(true), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert!(crate::db::release::count_unmatched());
    }

    #[test]
    fn archive_settings_default_validate_and_reach_the_rule() {
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        assert!(s.show_era_cards && s.show_version_counts, "on by default");
        assert_eq!(s.archive_folder_keywords, ["Unreleased", "Leaks", "Demos", "Sessions", "Snippets"]);
        for k in ["archiveFolderKeywords", "showEraCards", "showVersionCounts"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        s.apply(&SettingsPatch {
            archive_folder_keywords: Some(vec![" Vault ".into(), "vault".into(), "".into(), "Bounces".into()]),
            show_era_cards: Some(false),
            show_version_counts: Some(false),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.archive_folder_keywords, ["Vault", "Bounces"], "trimmed, once each");
        assert!(!s.show_era_cards && !s.show_version_counts);
        publish(&s, &live, &db);
        assert_eq!(crate::db::release::folder_keywords(), ["Vault", "Bounces"]);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["showEraCards"], false);
        assert_eq!(json["archiveFolderKeywords"][0], "Vault");
        for bad in [vec!["a/b".to_string()], vec!["x".repeat(41)], (0..21).map(|i| format!("k{i}")).collect()] {
            assert!(s.apply(&SettingsPatch { archive_folder_keywords: Some(bad), ..Default::default() }).is_err());
        }
        // An empty list turns the hint off.
        s.apply(&SettingsPatch { archive_folder_keywords: Some(Vec::new()), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert!(crate::db::release::folder_keywords().is_empty());
        crate::db::release::set_folder_keywords(crate::db::release::default_folder_keywords());
    }

    #[test]
    fn release_status_settings_round_trip_validate_and_reach_the_reader() {
        use crate::tags::provenance::{self, FileRelease, ValueMap};
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        assert_eq!(s.release_status_tag, "", "Auto by default");
        assert!(s.release_status_values.is_empty());
        for k in ["releaseStatusTag", "releaseStatusValues"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
            assert!(!DEVICE_SETTINGS.contains(&k), "{k} isn't device only");
        }
        let vm = |v: &str, s: FileRelease| ValueMap { value: v.into(), status: s };
        s.apply(&SettingsPatch {
            release_status_tag: Some(" Provenance ".into()),
            release_status_values: Some(vec![
                vm(" Vault copy ", FileRelease::Unreleased),
                vm("", FileRelease::Released),
                vm("vault-copy", FileRelease::Leaked),
                vm("Web rip", FileRelease::Released),
            ]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.release_status_tag, "Provenance", "trimmed");
        assert_eq!(s.release_status_values, [vm("vault-copy", FileRelease::Leaked), vm("Web rip", FileRelease::Released)], "blank dropped, the same value again replaces it");
        publish(&s, &live, &db);
        assert_eq!(provenance::custom_key().as_deref(), Some("PROVENANCE"));
        assert_eq!(provenance::map_value("Vault Copy", &provenance::config()), Some(FileRelease::Leaked));
        // Through JSON and back, as the sync file and the UI see it.
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["releaseStatusTag"], "Provenance");
        assert_eq!(json["releaseStatusValues"][1], serde_json::json!({ "value": "Web rip", "status": "released" }));
        let back: Settings = serde_json::from_value(json).unwrap();
        assert_eq!(back.release_status_values, s.release_status_values);
        let patch: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "releaseStatusValues": [{ "value": "OG", "status": "alternate" }] })).unwrap();
        s.apply(&patch).unwrap();
        assert_eq!(s.release_status_values, [vm("OG", FileRelease::Alternate)]);
        // Refused: too long, an equals sign, too many values, a long value.
        for bad in ["x".repeat(STATUS_TAG_LEN_MAX + 1), "A=B".to_string()] {
            assert!(s.apply(&SettingsPatch { release_status_tag: Some(bad), ..Default::default() }).is_err());
        }
        let many: Vec<ValueMap> = (0..=STATUS_VALUES_MAX).map(|i| vm(&format!("v{i}"), FileRelease::Released)).collect();
        assert!(s.apply(&SettingsPatch { release_status_values: Some(many), ..Default::default() }).is_err());
        let long = vec![vm(&"x".repeat(STATUS_VALUE_LEN_MAX + 1), FileRelease::Released)];
        assert!(s.apply(&SettingsPatch { release_status_values: Some(long), ..Default::default() }).is_err());
        assert_eq!(s.release_status_tag, "Provenance", "a refused patch changes nothing");
        // "Auto" and blank both go back to Auto.
        s.apply(&SettingsPatch { release_status_tag: Some("auto".into()), ..Default::default() }).unwrap();
        assert_eq!(s.release_status_tag, "");
        publish(&s, &live, &db);
        assert_eq!(provenance::custom_key(), None);
        provenance::set_config(provenance::Config::default());
    }

    #[test]
    fn tag_editor_settings_round_trip_and_reach_the_editor() {
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        assert!(s.music_folder.is_empty(), "not set");
        assert!(s.rescan_after_tag_edit && s.ask_before_many_files, "both on");
        for k in ["rescanAfterTagEdit", "askBeforeManyFiles"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        for k in ["musicFolder", "musicFolderServer"] {
            assert!(DEVICE_SETTINGS.contains(&k), "{k} is this device only");
        }
        assert_eq!(s.tag_edit_options().mapping, None);
        s.apply(&SettingsPatch { rescan_after_tag_edit: Some(false), ..Default::default() }).unwrap();
        s.music_folder = "M:\\".into();
        s.music_folder_server = "/data/music".into();
        publish(&s, &live, &db);
        // Read the options from the settings themselves: the published copy is
        // shared by every test, and another test may reset it at the same time.
        let o = s.tag_edit_options();
        assert!(!o.rescan);
        assert_eq!(o.mapping.unwrap().to_local("/data/music/A/B/01.flac").as_deref(), Some("M:\\A\\B\\01.flac"));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["musicFolder"], "M:\\");
        assert_eq!(json["askBeforeManyFiles"], true);
    }

    #[test]
    fn musicbrainz_check_setting_follows_musicbrainz() {
        use crate::db::release::{ReleaseStatus, release_status, use_musicbrainz};
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        assert!(!s.check_unmatched_musicbrainz, "it asks MusicBrainz, so it starts off");
        assert!(SYNCED_SETTINGS.contains(&"checkUnmatchedMusicbrainz"));
        publish(&s, &live, &db);
        assert!(!use_musicbrainz());
        s.apply(&SettingsPatch { check_unmatched_musicbrainz: Some(true), info_musicbrainz: Some(true), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert!(use_musicbrainz());
        let found = || release_status(None, &[] as &[&str], Some(false), None, None, Some(true)).0;
        assert_eq!(found(), ReleaseStatus::PlexMissed);
        // Off: MusicBrainz answers stop counting.
        let patch = SettingsPatch { check_unmatched_musicbrainz: Some(false), ..Default::default() };
        assert!(patch.touches_mixes());
        s.apply(&patch).unwrap();
        publish(&s, &live, &db);
        assert!(!use_musicbrainz());
        assert_eq!(found(), ReleaseStatus::ProbablyUnreleased);
        assert_eq!(serde_json::to_value(&s).unwrap()["checkUnmatchedMusicbrainz"], false);
        // On again, but MusicBrainz itself off: still off.
        s.apply(&SettingsPatch { check_unmatched_musicbrainz: Some(true), info_musicbrainz: Some(false), ..Default::default() })
            .unwrap();
        publish(&s, &live, &db);
        assert!(!use_musicbrainz());
        s.apply(&SettingsPatch { info_musicbrainz: Some(true), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert!(use_musicbrainz());
        // Going offline keeps stored answers counting.
        s.apply(&SettingsPatch { go_offline: Some(true), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert!(use_musicbrainz());
    }

    #[test]
    fn discord_settings_publish_with_the_private_session() {
        let (db, _d) = db();
        let live = Live::default();
        let mut s = Settings::default();
        s.apply(&SettingsPatch {
            discord_status: Some(false),
            discord_clear_on_pause: Some(false),
            discord_upload_art: Some(true),
            discord_status_line: Some(StatusLine::Artist),
            discord_upload_covers: Some(true),
            private_session: Some(true),
            ..Default::default()
        })
        .unwrap();
        publish(&s, &live, &db);
        let d = live.discord.get();
        assert!(!d.enabled && !d.clear_on_pause && d.upload_art && d.private_session);
        assert_eq!(d.status_line, StatusLine::Artist);
        assert!(d.upload_covers);
        assert_eq!(serde_json::to_value(&s).unwrap()["discordStatusLine"], "artist");
        assert!(d.show_unreleased && d.unreleased_art && d.find_song && d.cover_archive);
    }

    #[test]
    fn settings_saved_by_an_older_build_load_with_new_defaults() {
        let (db, _d) = db();
        db.write(|c| {
            kv_set(c, KEY, r#"{"privateSession":true,"reportToPlex":false,"volume":0.3,"shuffleStyle":"standard"}"#)
        })
        .unwrap();
        let s = load(&db);
        assert!(s.private_session);
        assert!(!s.report_plays);
        assert_eq!(s.shuffle_style, ShuffleStyle::Standard);
        let d = Settings::default();
        assert_eq!(
            (s.quality_home, s.quality_away, s.show_format_badge, s.resume_contexts),
            (d.quality_home, d.quality_away, d.show_format_badge, d.resume_contexts)
        );
        assert_eq!((s.precache_count, s.art_cache_mb), (5, 2048));
        assert_eq!((s.popular_source, s.artwork_colours, s.reduce_motion), (PopularSource::Global, true, ReduceMotion::System));
    }

    #[test]
    fn the_old_catbox_switch_becomes_cover_uploads_with_automatic_hosts() {
        let (db, _d) = db();
        db.write(|c| kv_set(c, KEY, r#"{"discordUploadCatbox":true,"discordUploadArt":true}"#)).unwrap();
        let s = load(&db);
        assert!(s.discord_upload_covers && s.discord_upload_art);
        assert_eq!(s.discord_cover_host, CoverHost::Auto);
        let saved = serde_json::to_value(&s).unwrap();
        assert_eq!(saved["discordUploadCovers"], true);
        assert!(saved.get("discordUploadCatbox").is_none(), "saved under the new name only");
        db.write(|c| kv_set(c, KEY, r#"{"discordUploadCatbox":false}"#)).unwrap();
        assert!(!load(&db).discord_upload_covers);
        // The new name wins if both are somehow there.
        let v = migrate_names(serde_json::json!({ "discordUploadCatbox": true, "discordUploadCovers": false }));
        assert_eq!(v, serde_json::json!({ "discordUploadCovers": false }));
        // The host choice is saved and published.
        let mut s = Settings::default();
        s.apply(&serde_json::from_str(r#"{"discordUploadCovers":true,"discordCoverHost":"x0"}"#).unwrap()).unwrap();
        assert_eq!((s.discord().upload_covers, s.discord().cover_host), (true, CoverHost::X0));
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"discordCoverHost":"imgur"}"#).is_err());
        assert!(DEVICE_SETTINGS.contains(&"discordUploadCovers") && DEVICE_SETTINGS.contains(&"discordCoverHost"));
    }

    #[test]
    fn lidarr_address_is_checked_and_tidied() {
        let mut s = Settings::default();
        assert!(s.lidarr_url.is_empty(), "Lidarr is off until set up");
        s.apply(&SettingsPatch { lidarr_url: Some(" http://10.20.30.40:8686/ ".into()), ..Default::default() }).unwrap();
        assert_eq!(s.lidarr_url, "http://10.20.30.40:8686");
        s.apply(&SettingsPatch { lidarr_url: Some("https://nas.local/lidarr".into()), ..Default::default() }).unwrap();
        assert_eq!(s.lidarr_url, "https://nas.local/lidarr");
        for bad in ["nas:8686", "ftp://nas", "http://user:pw@nas:8686", "http://nas:8686/?apikey=x", "http://"] {
            assert!(s.apply(&SettingsPatch { lidarr_url: Some(bad.into()), ..Default::default() }).is_err(), "{bad}");
        }
        assert_eq!(s.lidarr_url, "https://nas.local/lidarr", "a bad address leaves the old one");
        s.apply(&SettingsPatch { lidarr_url: Some("  ".into()), ..Default::default() }).unwrap();
        assert!(s.lidarr_url.is_empty());
        s.apply(&SettingsPatch { lidarr_away_url: Some("https://lidarr.example.com/".into()), ..Default::default() }).unwrap();
        assert_eq!(s.lidarr_away_url, "https://lidarr.example.com");
        assert!(s.apply(&SettingsPatch { lidarr_away_url: Some("lidarr.example.com".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn describe_playlist_setting_defaults_on_syncs_and_applies() {
        let mut s = Settings::default();
        assert!(s.show_describe_playlist);
        assert!(SYNCED_SETTINGS.contains(&"showDescribePlaylist"));
        let p: SettingsPatch = serde_json::from_str(r#"{"showDescribePlaylist":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.show_describe_playlist);
    }

    #[test]
    fn sound_map_setting_defaults_on_syncs_and_applies() {
        let mut s = Settings::default();
        assert!(s.show_sound_map);
        assert!(SYNCED_SETTINGS.contains(&"showSoundMap"));
        let p: SettingsPatch = serde_json::from_str(r#"{"showSoundMap":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.show_sound_map);
    }

    #[test]
    fn upgrade_settings_default_sync_check_and_round_trip() {
        let mut s = Settings::default();
        assert!(s.lidarr_staging_folder.is_empty(), "upgrades are off until a staging folder is set");
        assert!(!s.upgrades_ask, "swaps don't ask first: better copies' first week only lists them");
        assert!(s.better_copies && s.better_copies_aim == crate::lidarr::modes::Target::Lossless);
        assert_eq!(s.upgrade_official_prefix, "Official");
        for k in ["lidarrStagingFolder", "upgradesAsk", "upgradeOfficialPrefix", "betterCopies", "betterCopiesAim"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let p: SettingsPatch =
            serde_json::from_str(r#"{"lidarrStagingFolder":" /downloads/upgrades/ ","upgradesAsk":false,"betterCopies":false,"betterCopiesAim":"hiRes"}"#).unwrap();
        s.apply(&p).unwrap();
        assert_eq!(s.lidarr_staging_folder, "/downloads/upgrades");
        assert!(!s.upgrades_ask && !s.better_copies);
        assert_eq!(s.better_copies_aim, crate::lidarr::modes::Target::HiRes);
        // Through the stored form and back.
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!((back.lidarr_staging_folder.as_str(), back.upgrades_ask), ("/downloads/upgrades", false));
        for ok in [r"D:\Upgrades\", r"\\nas\upgrades", "/up"] {
            assert!(staging_folder(ok).is_ok(), "{ok}");
        }
        for bad in ["upgrades", "/", r"D:\", "/a/../b", "D:"] {
            assert!(staging_folder(bad).is_err(), "{bad}");
        }
        s.apply(&SettingsPatch { lidarr_staging_folder: Some("  ".into()), ..Default::default() }).unwrap();
        assert!(s.lidarr_staging_folder.is_empty(), "blank turns upgrades off");
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(!old.upgrades_ask && old.lidarr_staging_folder.is_empty());
        // Saved before better copies: asking turns off once, and stays the user's after.
        let (m, _) = parse_stored(r#"{"upgradesAsk":true}"#);
        assert!(m.better_copies && !m.upgrades_ask);
        let (m, _) = parse_stored(r#"{"upgradesAsk":true,"betterCopies":false}"#);
        assert!(!m.better_copies && m.upgrades_ask, "chosen since: left alone");
    }

    #[test]
    fn lineage_settings_default_sync_and_apply() {
        let mut s = Settings::default();
        assert!(s.show_lineage && s.compare_level_match);
        for k in ["showLineage", "compareLevelMatch"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let p: SettingsPatch = serde_json::from_str(r#"{"showLineage":false,"compareLevelMatch":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.show_lineage && !s.compare_level_match);
    }

    #[test]
    fn stats_settings_default_sync_and_apply() {
        let mut s = Settings::default();
        assert!(s.stats_page && s.stats_strip && s.monthly_stats);
        assert!(!s.stats_compare, "comparing with friends is opt-in");
        for k in ["statsPage", "statsStrip", "monthlyStats", "statsCompare"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let p: SettingsPatch =
            serde_json::from_str(r#"{"statsPage":false,"statsStrip":false,"monthlyStats":false,"statsCompare":true}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.stats_page && !s.stats_strip && !s.monthly_stats && s.stats_compare);
    }

    #[test]
    fn unreleased_rule_starts_from_the_switches_already_saved() {
        assert_eq!(Settings::default().unreleased_sharing, UnreleasedSharing::Ask);
        assert!(SYNCED_SETTINGS.contains(&"unreleasedSharing"));
        let (db, _d) = db();
        // Every switch shares: Always.
        let all = r#"{"discordShowUnreleased":true,"discordUnreleasedArt":true,"mixUnreleased":true,"scrobbleUnreleased":true,"listenHideUnreleased":false,"shareUnreleased":true,"shareTranscriptionsUnreleased":true}"#;
        db.write(|c| kv_set(c, KEY, all)).unwrap();
        let s = load(&db);
        assert_eq!(s.unreleased_sharing, UnreleasedSharing::Always);
        assert!(s.scrobble_unreleased && s.share_unreleased, "the switches stay as they were");
        // None shares: Never.
        let none = r#"{"discordShowUnreleased":false,"discordUnreleasedArt":false,"mixUnreleased":false,"listenHideUnreleased":true}"#;
        db.write(|c| kv_set(c, KEY, none)).unwrap();
        let s = load(&db);
        assert_eq!(s.unreleased_sharing, UnreleasedSharing::Never);
        assert!(!s.mix_unreleased && s.listen_hide_unreleased);
        // A mix (the defaults are one): Ask each time.
        db.write(|c| kv_set(c, KEY, r#"{"theme":"light"}"#)).unwrap();
        assert_eq!(load(&db).unreleased_sharing, UnreleasedSharing::Ask);
        // A rule already saved is kept.
        db.write(|c| kv_set(c, KEY, r#"{"unreleasedSharing":"never","mixUnreleased":true}"#)).unwrap();
        let s = load(&db);
        assert_eq!(s.unreleased_sharing, UnreleasedSharing::Never);
        assert!(s.mix_unreleased);
        let p: SettingsPatch = serde_json::from_str(r#"{"unreleasedSharing":"always"}"#).unwrap();
        assert_eq!(p.unreleased_sharing, Some(UnreleasedSharing::Always));
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"unreleasedSharing":"sometimes"}"#).is_err());
    }

    #[test]
    fn monthly_stats_on_profile_carries_over_as_monthly_stats() {
        let (db, _d) = db();
        db.write(|c| kv_set(c, KEY, r#"{"monthlyStatsOnProfile":false,"statsPage":false}"#)).unwrap();
        let s = load(&db);
        assert!(!s.monthly_stats && !s.stats_page, "the stored value carries over");
        let saved = serde_json::to_value(&s).unwrap();
        assert_eq!(saved["monthlyStats"], false);
        assert!(saved.get("monthlyStatsOnProfile").is_none(), "saved under the new name only");
        // The new name wins if both are there.
        let v = migrate_names(serde_json::json!({ "monthlyStatsOnProfile": false, "monthlyStats": true }));
        assert_eq!(v, serde_json::json!({ "monthlyStats": true }));
        // A settings file or patch from an earlier build still sets it.
        let p: SettingsPatch = serde_json::from_str(r#"{"monthlyStatsOnProfile":false}"#).unwrap();
        assert_eq!(p.monthly_stats, Some(false));
        let doc = serde_json::json!({ "kind": EXPORT_KIND, "version": 1, "settings": { "monthlyStatsOnProfile": false } });
        let (p, report) = import_patch(&doc).unwrap();
        assert_eq!((p.monthly_stats, report.applied), (Some(false), 1));
        // Off by default never: a fresh install shows the recaps.
        assert!(Settings::default().monthly_stats);
    }

    #[test]
    fn history_shelf_settings_default_on_sync_and_apply() {
        let mut s = Settings::default();
        assert!(s.home_on_this_day && s.home_time_travel, "both shelves start on");
        for k in ["homeOnThisDay", "homeTimeTravel"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
            assert!(!DEVICE_SETTINGS.contains(&k), "{k} is not per device");
        }
        let p: SettingsPatch = serde_json::from_str(r#"{"homeOnThisDay":false,"homeTimeTravel":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.home_on_this_day && !s.home_time_travel);
    }

    #[test]
    fn wrapped_settings_default_sync_and_apply() {
        let mut s = Settings::default();
        assert!(s.wrapped_top_songs, "Wrapped and Top Songs are on");
        assert!(!s.top_songs_show_plays, "plays under titles are off on yearly lists");
        for k in ["wrappedTopSongs", "topSongsShowPlays"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let p: SettingsPatch = serde_json::from_str(r#"{"wrappedTopSongs":false,"topSongsShowPlays":true}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.wrapped_top_songs && s.top_songs_show_plays);
    }

    #[test]
    fn new_feature_settings_default_and_check_the_model_name() {
        let mut s = Settings::default();
        assert!(s.bookmarks_in_library);
        assert!(!s.scrobble_lastfm && !s.scrobble_listenbrainz && !s.scrobble_unreleased);
        assert_eq!(s.ai_provider, crate::smart::prompt::AiProvider::None);
        assert_eq!(s.ai_model, crate::smart::prompt::DEFAULT_MODEL);
        let bad = SettingsPatch { ai_model: Some("rm -rf /".into()), ..Default::default() };
        assert!(s.apply(&bad).is_err());
        s.apply(&SettingsPatch { ai_model: Some("  ".into()), ..Default::default() }).unwrap();
        assert_eq!(s.ai_model, crate::smart::prompt::DEFAULT_MODEL, "empty goes back to the default");
        // Older stored settings without the new fields read as the defaults.
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.bookmarks_in_library && old.ai_provider == crate::smart::prompt::AiProvider::None);
    }

    #[tokio::test]
    async fn set_persists_across_reopen_and_publishes() {
        let (db, dir) = db();
        let live = Live::default();
        let st = SettingsState::new(db.clone(), live.clone());
        st.set(SettingsPatch {
            private_session: Some(true),
            report_plays: Some(false),
            volume: Some(0.25),
            shuffle_style: Some(ShuffleStyle::Standard),
            quality_home: Some(StreamQuality::Kbps256),
            quality_away: Some(StreamQuality::Original),
            show_format_badge: Some(false),
            resume_contexts: Some(false),
            precache_count: Some(12),
            popular_source: Some(PopularSource::MyPlays),
            art_cache_mb: Some(512),
            artwork_colours: Some(false),
            reduce_motion: Some(ReduceMotion::On),
            home_shortcuts: Some(false),
            home_colour_wash: Some(false),
            search_suggestions: Some(false),
            search_recents: Some(false),
            media_keys: Some(false),
            media_session: Some(false),
            close_to_tray: Some(true),
            launch_at_login: Some(true),
            update_by_itself: Some(false),
            ab_loop_handles: Some(false),
            up_next_line: Some(false),
            volume_percent: Some(false),
            notify_track_change: Some(true),
            playlist_ask_duplicates: Some(false),
            playlist_new_name: Some("  Mix #N ".into()),
            info_wikipedia: Some(false),
            info_lastfm: Some(true),
            info_fanart: Some(true),
            info_audiodb: Some(true),
            info_listenbrainz: Some(false),
            link_featured: Some(false),
            liked_means: Some(LikedMeans::FourUp),
            like_control_rows: Some(LikeControlRows::Always),
            show_plex_players: Some(false),
            act_as_plex_player: Some(true),
            move_stops_old_device: Some(false),
            crossfade: Some(CrossfadeMode::Fixed),
            crossfade_seconds: Some(9),
            crossfade_skip_albums: Some(false),
            leveling: Some(Leveling::Album),
            preamp_db: Some(-3.5),
            limiter: Some(false),
            eq_enabled: Some(true),
            eq_bands: Some([1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, -2.0, -1.0]),
            eq_preset: None,
            share_public_links: Some(false),
            show_cast_devices: Some(false),
            discord_status: Some(false),
            discord_show_unreleased: Some(false),
            discord_unreleased_art: Some(false),
            discord_clear_on_pause: Some(false),
            discord_find_song: Some(false),
            discord_cover_archive: Some(false),
            discord_upload_art: Some(true),
            discord_upload_covers: Some(true),
            discord_status_line: Some(StatusLine::Song),
            show_plex_avatar: Some(false),
            lyrics_mode: Some(LyricsMode::Off),
            lyrics_lrclib: Some(true),
            lyrics_prefer_own: Some(true),
            lyrics_show_add: Some(false),
            full_window_hide_controls: Some(false),
            read_file_tags: Some(false),
            explicit_content: Some(ExplicitContent::Filtered),
            show_fan_edits: Some(true),
            group_editions: Some(false),
            drag_and_drop: Some(false),
            transcribe_lyrics: Some(true),
            transcribe_model: Some(crate::lyrics::transcribe::model::ModelKind::Medium),
            transcribe_twice: Some(false),
            transcribe_gpu: Some(crate::lyrics::transcribe::gpu::GpuMode::Off),
            transcribe_processor: Some(crate::lyrics::transcribe::pace::ProcessorUse::Balanced),
            transcribe_pause_busy: Some(false),
            transcribe_faster_away: Some(false),
            show_auto_lyrics: Some(false),
            sync_transcriptions: Some(false),
            share_transcriptions: Some(false),
            share_transcriptions_unreleased: Some(true),
            show_to_my_devices: Some(false),
            computer_name: Some("Den".into()),
            show_airplay_locked: Some(true),
            download_quality: Some(DownloadQuality::Kbps192),
            download_limit_gb: Some(50),
            download_home_only: Some(false),
            download_liked: Some(true),
            go_offline: Some(false),
            home_mixes: Some(false),
            mix_variety: Some(crate::mixes::Variety::Familiar),
            mix_exclude_artists: Some(vec!["7".into()]),
            mix_exclude_genres: None,
            mix_exclude_albums: Some(vec![]),
            mix_unreleased: Some(false),
            daylist_hours: Some(1),
            queue_end: Some(QueueEnd::Stop),
            smart_shuffle: Some(true),
            show_friend_activity: Some(false),
            share_activity: Some(false),
            whats_new_announcements: Some(false),
            notify_new_releases: Some(true),
            listen_guests_control: Some(false),
            listen_relay: Some(" https://relay.example.org/ ".into()),
            listen_invite_hours: Some(1),
            listen_name: Some(" DJ Sam ".into()),
            listen_hide_unreleased: Some(true),
            share_offer_server: Some(false),
            share_default_libraries: Some(vec![" 3".into(), "7".into(), "3".into()]),
            share_hide_unreleased: Some(false),
            share_allow_downloads: Some(true),
            share_accept_invites: Some(false),
            discord_listen_along: Some(false),
            bookmarks_in_library: Some(false),
            scrobble_lastfm: Some(true),
            scrobble_listenbrainz: Some(true),
            scrobble_unreleased: Some(true),
            ai_provider: Some(crate::smart::prompt::AiProvider::Anthropic),
            ai_model: Some(" claude-sonnet-5-5 ".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        // Scrobbling sees its switches, and the private session.
        assert!(live.scrobble.lastfm.load(Ordering::Relaxed) && live.scrobble.listenbrainz.load(Ordering::Relaxed));
        assert!(live.scrobble.unreleased.load(Ordering::Relaxed) && live.scrobble.private_session.load(Ordering::Relaxed));
        // Friend activity, What's New and listening sessions see their switches.
        assert!(!live.social.show_activity.load(Ordering::Relaxed));
        assert!(!live.social.whats_new.load(Ordering::Relaxed));
        assert!(live.social.notify_releases.load(Ordering::Relaxed));
        assert!(!live.social.listen.guests_control.load(Ordering::Relaxed));
        assert_eq!(*live.social.listen.relay.read(), "https://relay.example.org");
        assert_eq!(live.social.listen.invite_hours.load(Ordering::Relaxed), 1);
        assert_eq!(*live.social.listen.name.read(), "DJ Sam");
        assert!(live.social.listen.hide_unreleased.load(Ordering::Relaxed));
        // Sharing sees its switches and the default libraries, tidied.
        let sh = &live.social.sharing;
        assert!(!sh.offer.load(Ordering::Relaxed) && !sh.hide_unreleased.load(Ordering::Relaxed) && !sh.accept_in_app.load(Ordering::Relaxed));
        assert!(sh.allow_downloads.load(Ordering::Relaxed));
        assert_eq!(*sh.default_libraries.read(), ["3", "7"]);
        assert!(live.social.private_session.load(Ordering::Relaxed));
        assert!(!live.tracking.share_activity.load(Ordering::Relaxed));
        assert!(!live.discord.get().listen_along);
        st.set(SettingsPatch {
            sync_enabled: Some(true),
            sync_settings: Some(false),
            sync_library: Some(true),
            sync_follows: Some(false),
            sync_lyrics: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
        // On with no folder chosen counts as off.
        assert!(!live.sync.get().enabled);
        assert!(!live.sync.get().groups.settings && live.sync.get().groups.library && !live.sync.get().groups.follows);
        assert!(!live.lyrics_show_auto.load(Ordering::Relaxed));
        assert!(!live.sync_transcriptions.load(Ordering::Relaxed));
        assert!(!live.share_public_links.load(Ordering::Relaxed));
        assert!(!live.remote.show_cast());
        assert!(!live.discord.get().enabled && live.discord.get().upload_art && live.discord.get().private_session);
        {
            use crate::artistinfo::InfoSource as Src;
            // The artist info service sees the switches at once.
            assert!(!live.artist_info.get(Src::Wikipedia));
            assert!(live.artist_info.get(Src::Lastfm) && live.artist_info.get(Src::Fanart) && live.artist_info.get(Src::Audiodb));
            assert!(!live.artist_info.get(Src::Listenbrainz));
        }
        assert!(live.tracking.private_session.load(Ordering::Relaxed));
        assert!(!live.tracking.report_plays.load(Ordering::Relaxed));
        assert_eq!((live.streams.home(), live.streams.away()), (Some(256), None));
        assert_eq!(db.popular_source(), PopularSource::MyPlays);
        assert!(!db.link_featured());
        assert_eq!(live.art_cap.load(Ordering::Relaxed), 512 * MB);
        // Media controls, tray and launch at login get the change at once.
        assert_eq!(live.platform.get(), PlatformSettings { media_keys: false, media_session: false, close_to_tray: true, launch_at_login: true, go_offline: false, widget_song: true, car_words: CarWords::Car });

        // Partial patch leaves other fields alone.
        st.set(SettingsPatch { report_plays: Some(true), ..Default::default() }).await.unwrap();
        drop(st);
        drop(db);

        let db2 = DbHandle::open(dir.path().join("s.db")).unwrap();
        let fresh = Live::default();
        let st2 = SettingsState::new(db2.clone(), fresh.clone());
        let s = st2.get().await.unwrap();
        assert!(s.private_session);
        assert!(s.report_plays);
        assert!(s.transcribe_lyrics && !s.show_auto_lyrics);
        assert_eq!(s.transcribe_model, Some(crate::lyrics::transcribe::model::ModelKind::Medium));
        assert!(!s.transcribe_twice);
        assert_eq!(s.transcribe_gpu, crate::lyrics::transcribe::gpu::GpuMode::Off);
        assert_eq!(s.transcribe_processor, crate::lyrics::transcribe::pace::ProcessorUse::Balanced);
        assert!(!s.transcribe_pause_busy && !s.transcribe_faster_away);
        assert!(!s.sync_transcriptions && !s.share_transcriptions && s.share_transcriptions_unreleased);
        assert!(!fresh.sync_transcriptions.load(Ordering::Relaxed));
        assert!(!fresh.lyrics_show_auto.load(Ordering::Relaxed));
        assert!(!s.info_wikipedia && s.info_lastfm && s.info_fanart && s.info_audiodb);
        assert!(!s.info_listenbrainz && !s.link_featured);
        assert!(fresh.artist_info.get(crate::artistinfo::InfoSource::Lastfm));
        assert!(!s.show_plex_players && s.act_as_plex_player && !s.move_stops_old_device);
        assert!(!s.share_public_links && !fresh.share_public_links.load(Ordering::Relaxed));
        assert!(!fresh.remote.show_players() && *fresh.remote.allow_casting.borrow());
        assert_eq!(s.volume, 0.25);
        assert!(!s.read_file_tags && s.show_fan_edits && !s.group_editions);
        assert!(!s.drag_and_drop);
        assert_eq!((s.download_quality, s.download_limit_gb), (DownloadQuality::Kbps192, 50));
        assert!(!s.download_home_only && s.download_liked && !s.go_offline);
        assert_eq!(s.explicit_content, ExplicitContent::Filtered);
        assert!(db2.tag_view().filter_explicit, "the library view follows at start");
        assert_eq!(s.shuffle_style, ShuffleStyle::Standard);
        assert_eq!((s.quality_home, s.quality_away), (StreamQuality::Kbps256, StreamQuality::Original));
        assert!(!s.show_format_badge && !s.resume_contexts && !s.artwork_colours);
        assert_eq!((s.precache_count, s.art_cache_mb), (12, 512));
        assert_eq!((s.popular_source, s.reduce_motion), (PopularSource::MyPlays, ReduceMotion::On));
        assert!(!s.search_suggestions && !s.search_recents);
        assert!(!s.show_plex_avatar);
        assert!(!s.media_keys && !s.media_session && s.close_to_tray && s.launch_at_login);
        assert_eq!(
            fresh.platform.get(),
            PlatformSettings { media_keys: false, media_session: false, close_to_tray: true, launch_at_login: true, go_offline: false, widget_song: true, car_words: CarWords::Car }
        );
        assert!(!s.ab_loop_handles && !s.up_next_line && !s.volume_percent && s.notify_track_change);
        assert!(!s.playlist_ask_duplicates);
        assert_eq!(s.playlist_new_name, "Mix #N");
        assert_eq!((s.crossfade, s.crossfade_seconds, s.crossfade_skip_albums), (CrossfadeMode::Fixed, 9, false));
        assert_eq!((s.leveling, s.preamp_db, s.limiter, s.eq_enabled), (Leveling::Album, -3.5, false, true));
        assert_eq!(s.eq_bands[2], 3.0);
        assert_eq!(s.eq_preset, "custom");
        assert_eq!((s.liked_means, s.like_control_rows), (LikedMeans::FourUp, LikeControlRows::Always));
        assert_eq!(s.liked_min_rating(), 8.0);
        // Loaded at startup into the live switches.
        assert!(fresh.notify_track_change.load(Ordering::Relaxed));
        assert!(fresh.tracking.private_session.load(Ordering::Relaxed));
        assert!(fresh.tracking.report_plays.load(Ordering::Relaxed));
        assert_eq!(fresh.streams.home(), Some(256));
        assert_eq!(db2.popular_source(), PopularSource::MyPlays);
    }

    #[test]
    fn ranges_are_clamped_and_volume_must_be_finite() {
        let mut s = Settings::default();
        s.apply(&SettingsPatch { volume: Some(3.0), ..Default::default() }).unwrap();
        assert_eq!(s.volume, 1.0);
        s.apply(&SettingsPatch { volume: Some(-1.0), ..Default::default() }).unwrap();
        assert_eq!(s.volume, 0.0);
        assert!(s.apply(&SettingsPatch { volume: Some(f32::NAN), ..Default::default() }).is_err());
        s.apply(&SettingsPatch { precache_count: Some(0), art_cache_mb: Some(1), ..Default::default() }).unwrap();
        assert_eq!((s.precache_count, s.art_cache_mb), (1, ART_CACHE_MIN_MB));
        s.apply(&SettingsPatch { precache_count: Some(500), ..Default::default() }).unwrap();
        assert_eq!(s.precache_count, 50);
    }

    #[test]
    fn unknown_and_missing_fields_fall_back_to_defaults() {
        let (db, _d) = db();
        db.write(|c| kv_set(c, KEY, r#"{"privateSession":true,"somethingNew":1,"precacheCount":999}"#)).unwrap();
        let s = load(&db);
        assert!(s.private_session);
        assert!(s.report_plays);
        assert_eq!(s.precache_count, PRECACHE_MAX);
        db.write(|c| kv_set(c, KEY, "not json")).unwrap();
        assert_eq!(load(&db), Settings::default());
    }

    #[test]
    fn wire_format_is_camel_case() {
        let v = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(v["privateSession"], false);
        assert_eq!(v["reportPlays"], true);
        assert_eq!(v["shuffleStyle"], "spread");
        assert_eq!(v["qualityHome"], "original");
        assert_eq!(v["qualityAway"], "320");
        assert_eq!(v["showFormatBadge"], true);
        assert_eq!(v["showPlexAvatar"], true);
        assert_eq!(v["resumeContexts"], true);
        assert_eq!(v["precacheCount"], 5);
        assert_eq!(v["popularSource"], "global");
        assert_eq!(v["artCacheMb"], 2048);
        assert_eq!(v["artworkColours"], true);
        assert_eq!(v["reduceMotion"], "system");
        assert_eq!(v["searchSuggestions"], true);
        assert_eq!(v["searchRecents"], true);
        assert_eq!(v["mediaKeys"], true);
        assert_eq!(v["mediaSession"], true);
        assert_eq!(v["closeToTray"], false);
        assert_eq!(v["launchAtLogin"], false);
        assert_eq!(v["updateByItself"], true);
        assert_eq!(v["abLoopHandles"], true);
        assert_eq!(v["upNextLine"], true);
        assert_eq!(v["volumePercent"], true);
        assert_eq!(v["notifyTrackChange"], false);
        assert_eq!(v["infoWikipedia"], false);
        assert_eq!(v["infoLastfm"], false);
        assert_eq!(v["sharePublicLinks"], false);
        let p: SettingsPatch = serde_json::from_str(r#"{"shuffleStyle":"standard"}"#).unwrap();
        assert_eq!(p.shuffle_style, Some(ShuffleStyle::Standard));
        let p: SettingsPatch =
            serde_json::from_str(r#"{"qualityAway":"128","popularSource":"myPlays","reduceMotion":"off"}"#).unwrap();
        assert_eq!(p.quality_away, Some(StreamQuality::Kbps128));
        assert_eq!(p.popular_source, Some(PopularSource::MyPlays));
        assert_eq!(p.reduce_motion, Some(ReduceMotion::Off));
        assert_eq!(p.report_plays, None);
    }

    #[tokio::test]
    async fn output_device_is_stored_per_device_and_survives_other_changes() {
        let (db, dir) = db();
        let st = SettingsState::new(db.clone(), Live::default());
        assert_eq!(st.get().await.unwrap().output_device, None);
        st.set_output_device(Some("wasapi:usb".into())).await.unwrap();
        // A normal patch keeps it; a patch can't set it.
        let p: SettingsPatch = serde_json::from_str(r#"{"reportToPlex":false,"outputDevice":"x"}"#).unwrap();
        st.set(p).await.unwrap();
        drop(st);
        drop(db);
        let db2 = DbHandle::open(dir.path().join("s.db")).unwrap();
        let s = load(&db2);
        assert_eq!(s.output_device.as_deref(), Some("wasapi:usb"));
        assert!(!s.report_plays);
        assert!(serde_json::to_value(Settings::default()).unwrap()["outputDevice"].is_null());
        let st2 = SettingsState::new(db2, Live::default());
        st2.set_output_device(None).await.unwrap();
        assert_eq!(st2.get().await.unwrap().output_device, None);
    }

    #[test]
    fn quality_maps_to_kbps() {
        assert_eq!(StreamQuality::Original.kbps(), None);
        assert_eq!(StreamQuality::Kbps192.kbps(), Some(192));
    }

    #[tokio::test]
    async fn art_cache_size_setting_resizes_the_cache() {
        let (db, dir) = db();
        let cache = art(dir.path());
        cache.store("/a", 64, 64, &image(400_000)).unwrap();
        cache.store("/b", 64, 64, &image(400_000)).unwrap();
        let live = Live { art: Some(cache.clone()), ..Default::default() };
        let st = SettingsState::new(db, live.clone());
        assert_eq!(cache.cap(), 2048 * MB, "default cap published at startup");
        st.set(SettingsPatch { art_cache_mb: Some(ART_CACHE_MIN_MB), ..Default::default() }).await.unwrap();
        assert_eq!(cache.cap(), ART_CACHE_MIN_MB as u64 * MB);
        assert_eq!(live.art_cap.load(Ordering::Relaxed), ART_CACHE_MIN_MB as u64 * MB);
    }

    #[test]
    fn clear_cache_removes_every_image_and_reports_the_space() {
        let dir = tempfile::tempdir().unwrap();
        let cache = art(dir.path());
        cache.store("/a", 64, 64, &image(1000)).unwrap();
        cache.store("/b", 64, 64, &image(3000)).unwrap();
        assert_eq!(cache.size(), 4000);
        assert_eq!(clear_art(&cache).unwrap(), 4000);
        assert_eq!(cache.size(), 0);
        assert!(cache.lookup("/a", 64, 64).unwrap().is_none());
        assert_eq!(clear_art(&cache).unwrap(), 0);
    }

    #[test]
    fn listen_on_settings_default_and_reach_the_switches() {
        let s = Settings::default();
        assert!(s.show_plex_players && !s.act_as_plex_player && s.move_stops_old_device);
        let (db, _d) = db();
        let live = Live::default();
        let mut rx = live.remote.allow_casting.subscribe();
        let mut s = load(&db);
        s.apply(&SettingsPatch {
            show_plex_players: Some(false),
            act_as_plex_player: Some(true),
            move_stops_old_device: Some(false),
            ..Default::default()
        })
        .unwrap();
        publish(&s, &live, &db);
        assert!(!live.remote.show_players() && !live.remote.stop_old());
        assert!(rx.has_changed().unwrap());
        assert!(*rx.borrow_and_update());
    }

    #[test]
    fn platter_device_settings_default_and_reach_the_switches() {
        let s = Settings::default();
        assert_eq!(s.show_to_my_devices, cfg!(mobile), "a computer opens no port until asked; a phone shows itself");
        assert!(s.computer_name.is_empty() && !s.show_airplay_locked);
        let mut s = s;
        s.show_to_my_devices = true;
        let (db, _d) = db();
        let live = Live::default();
        publish(&s, &live, &db);
        assert!(*live.remote.announce.borrow());
        let mut rx = live.remote.announce.subscribe();
        let mut s = load(&db);
        s.apply(&SettingsPatch {
            show_to_my_devices: Some(false),
            computer_name: Some("  Studio  ".into()),
            show_airplay_locked: Some(true),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.computer_name, "Studio");
        publish(&s, &live, &db);
        assert!(rx.has_changed().unwrap());
        assert!(!*rx.borrow_and_update());
        assert_eq!(live.remote.computer_name(), "Studio");
        assert!(live.remote.show_airplay_locked());
        let long = "x".repeat(COMPUTER_NAME_MAX + 1);
        assert!(s.apply(&SettingsPatch { computer_name: Some(long), ..Default::default() }).is_err());
        // Empty goes back to the OS name.
        s.apply(&SettingsPatch { computer_name: Some(" ".into()), ..Default::default() }).unwrap();
        publish(&s, &live, &db);
        assert_eq!(live.remote.computer_name(), crate::remote::peer::os_computer_name());
    }

    #[tokio::test]
    async fn global_popular_with_no_source_on_ranks_by_plays() {
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("s.db")).unwrap();
        let st = SettingsState::new(db.clone(), Live::default());
        st.set(SettingsPatch { info_listenbrainz: Some(false), ..Default::default() }).await.unwrap();
        assert_eq!(db.popular_source(), PopularSource::MyPlays);
        st.set(SettingsPatch { info_lastfm: Some(true), ..Default::default() }).await.unwrap();
        assert_eq!(db.popular_source(), PopularSource::Global);
        st.set(SettingsPatch { link_featured: Some(false), ..Default::default() }).await.unwrap();
        assert!(!db.link_featured());
        assert!(db.search_typos());
        st.set(SettingsPatch { search_typos: Some(false), ..Default::default() }).await.unwrap();
        assert!(!db.search_typos());
    }

    #[test]
    fn a_saved_phone_gets_the_new_defaults_once() {
        let (db, _d) = db();
        let mut s = Settings { show_to_my_devices: false, lyrics_lrclib: false, ..Default::default() };
        save(&db, &s).unwrap();
        phone_defaults_once(&db, &mut s, true);
        assert!(s.show_to_my_devices && s.lyrics_lrclib);
        assert!(load(&db).show_to_my_devices, "saved");
        // Turned off again by the user: it stays off.
        s.show_to_my_devices = false;
        save(&db, &s).unwrap();
        phone_defaults_once(&db, &mut s, true);
        assert!(!s.show_to_my_devices && !load(&db).show_to_my_devices);
    }

    #[test]
    fn a_saved_computer_gets_transcription_on_once() {
        let (saved, _d) = db();
        let mut s = Settings { transcribe_lyrics: false, ..Default::default() };
        save(&saved, &s).unwrap();
        lyrics_on_once(&saved, &mut s, true);
        assert!(s.transcribe_lyrics && load_raw_transcribe(&saved));
        // Turned off again: it stays off.
        s.transcribe_lyrics = false;
        save(&saved, &s).unwrap();
        lyrics_on_once(&saved, &mut s, true);
        assert!(!s.transcribe_lyrics && !load_raw_transcribe(&saved));
        // A new install is only marked.
        let (fresh, _e) = db();
        let mut s = Settings { transcribe_lyrics: false, ..Default::default() };
        lyrics_on_once(&fresh, &mut s, false);
        assert!(!s.transcribe_lyrics);
        assert!(fresh.read(|c| kv_get(c, LYRICS_ON_KEY)).unwrap().is_some());
    }

    fn load_raw_transcribe(db: &DbHandle) -> bool {
        let raw = db.read(|c| kv_get(c, KEY)).unwrap().unwrap();
        serde_json::from_str::<Settings>(&raw).unwrap().transcribe_lyrics
    }

    #[test]
    fn a_new_phone_is_only_marked() {
        let (db, _d) = db();
        let mut s = Settings { lyrics_lrclib: false, ..Default::default() };
        phone_defaults_once(&db, &mut s, false);
        assert!(!s.lyrics_lrclib);
        assert!(db.read(|c| kv_get(c, PHONE_DEFAULTS_KEY)).unwrap().is_some());
    }

    #[test]
    fn lyrics_settings_default_and_reach_the_switch() {
        let s = Settings::default();
        assert_eq!(s.lyrics_mode, LyricsMode::AutoShow);
        assert!(s.lyrics_lrclib, "an empty lyrics view reads as broken");
        assert!(s.full_window_hide_controls);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["lyricsMode"], "autoShow");
        let (db, _d) = db();
        let live = Live::default();
        let mut s = load(&db);
        s.apply(&serde_json::from_str(r#"{"lyricsMode":"off","lyricsLrclib":true,"fullWindowHideControls":false}"#).unwrap())
            .unwrap();
        publish(&s, &live, &db);
        assert!(live.lyrics_lrclib.load(Ordering::Relaxed));
        assert_eq!(s.lyrics_mode, LyricsMode::Off);
        // Own lyrics: Plex's first, and "Add lyrics" offered, until changed.
        assert!(!s.lyrics_prefer_own && s.lyrics_show_add);
        assert!(!live.lyrics_prefer_own.load(Ordering::Relaxed));
        // Live versions: borrowed timing off until turned on.
        assert!(!s.lyrics_live_timing && !live.lyrics_live_timing.load(Ordering::Relaxed));
        assert!(SYNCED_SETTINGS.contains(&"lyricsLiveTiming"));
        s.apply(&serde_json::from_str(r#"{"lyricsPreferOwn":true,"lyricsShowAdd":false,"lyricsLiveTiming":true}"#).unwrap()).unwrap();
        publish(&s, &live, &db);
        assert!(live.lyrics_live_timing.load(Ordering::Relaxed));
        assert!(live.lyrics_prefer_own.load(Ordering::Relaxed));
        assert!(!s.lyrics_show_add);
        assert!(!s.full_window_hide_controls);
    }

    #[test]
    fn lyrics_trust_settings_default_scope_and_reach_the_switches() {
        let s = Settings::default();
        // Checking is on (it runs once the speech model is installed), timing
        // fixes are on, and other versions ask before taking released lyrics.
        assert!(s.lyrics_check_audio && s.lyrics_fix_timing && !s.lyrics_released_for_versions);
        assert!(DEVICE_SETTINGS.contains(&"lyricsCheckAudio") && DEVICE_SETTINGS.contains(&"lyricsFixTiming"));
        assert!(SYNCED_SETTINGS.contains(&"lyricsReleasedForVersions"));
        let (db, _d) = db();
        let live = Live::default();
        let mut s = load(&db);
        publish(&s, &live, &db);
        assert!(live.lyrics_check_audio.load(Ordering::Relaxed) && live.lyrics_fix_timing.load(Ordering::Relaxed));
        assert!(!live.lyrics_released_ok.load(Ordering::Relaxed));
        s.apply(
            &serde_json::from_str(r#"{"lyricsCheckAudio":false,"lyricsFixTiming":false,"lyricsReleasedForVersions":true}"#).unwrap(),
        )
        .unwrap();
        publish(&s, &live, &db);
        assert!(!live.lyrics_check_audio.load(Ordering::Relaxed) && !live.lyrics_fix_timing.load(Ordering::Relaxed));
        assert!(live.lyrics_released_ok.load(Ordering::Relaxed));
        // Kept.
        save(&db, &s).unwrap();
        let again = load(&db);
        assert!(!again.lyrics_check_audio && !again.lyrics_fix_timing && again.lyrics_released_for_versions);
    }

    #[test]
    fn home_leads_with_records_by_default_syncs_and_turns_off() {
        assert!(Settings::default().home_records_first);
        let old: Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert!(old.home_records_first, "settings saved before it existed get it on");
        assert!(SYNCED_SETTINGS.contains(&"homeRecordsFirst"));
        let p: SettingsPatch = serde_json::from_str(r#"{"homeRecordsFirst":false}"#).unwrap();
        let mut s = Settings::default();
        s.apply(&p).unwrap();
        assert!(!s.home_records_first);
        assert_eq!(serde_json::to_value(&s).unwrap()["homeRecordsFirst"], false);
    }

    #[test]
    fn the_visualizer_settings_have_their_defaults_and_scopes() {
        let d = Settings::default();
        assert!(d.visualizer_cover_tap);
        assert_eq!(d.visualizer_style, VisualizerStyle::Grooves);
        // Settings saved before they existed get the defaults.
        let old: Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert!(old.visualizer_cover_tap);
        for k in ["visualizerCoverTap", "visualizerStyle"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let p: SettingsPatch = serde_json::from_str(r#"{"visualizerCoverTap":false,"visualizerStyle":"bars"}"#).unwrap();
        let mut s = Settings::default();
        s.apply(&p).unwrap();
        assert!(!s.visualizer_cover_tap);
        assert_eq!(s.visualizer_style, VisualizerStyle::Bars);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["visualizerStyle"], "bars");
        assert_eq!(v["visualizerCoverTap"], false);
        assert_eq!(serde_json::to_value(VisualizerStyle::Blur).unwrap(), "blur");
        assert_eq!(serde_json::to_value(VisualizerStyle::Cover).unwrap(), "cover");
        assert_eq!(serde_json::from_str::<VisualizerStyle>(r#""cover""#).unwrap(), VisualizerStyle::Cover);
    }

    #[test]
    fn styles_from_before_the_rework_read_as_grooves_and_old_fields_are_dropped() {
        for old in ["sleeve", "glow", "ink", "light", "analyser", "meters", "scope"] {
            let raw = format!(r#"{{"visualizerStyle":"{old}","visualizerFps":30,"visualizerIntensity":"lively","visualizerButton":false}}"#);
            let (s, bad) = parse_stored(&raw);
            assert_eq!(s.visualizer_style, VisualizerStyle::Grooves, "{old}");
            assert!(bad.is_none(), "{old}: {bad:?}");
            assert!(s.visualizer_cover_tap);
        }
        let (s, bad) = parse_stored(r#"{"visualizerStyle":"confetti","privateSession":true}"#);
        assert_eq!(s.visualizer_style, VisualizerStyle::Grooves);
        assert!(s.private_session);
        assert!(bad.is_some_and(|b| b.contains("visualizerStyle")));
    }

    #[test]
    fn an_old_style_sent_by_an_older_device_becomes_grooves() {
        let old: Settings = serde_json::from_str(r#"{"visualizerStyle":"glow"}"#).unwrap();
        assert_eq!(serde_json::to_value(old).unwrap()["visualizerStyle"], "grooves");
        let p: SettingsPatch = serde_json::from_str(r#"{"visualizerStyle":"meters"}"#).unwrap();
        let mut s = Settings { visualizer_style: VisualizerStyle::Bars, ..Settings::default() };
        s.apply(&p).unwrap();
        assert_eq!(s.visualizer_style, VisualizerStyle::Grooves);
    }

    #[test]
    fn the_signal_path_badge_is_on_by_default_syncs_and_turns_off() {
        assert!(Settings::default().signal_path_badge);
        // Settings saved before it existed get it on.
        let old: Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert!(old.signal_path_badge);
        assert!(SYNCED_SETTINGS.contains(&"signalPathBadge"));
        let p: SettingsPatch = serde_json::from_str(r#"{"signalPathBadge":false}"#).unwrap();
        let mut s = Settings::default();
        s.apply(&p).unwrap();
        assert!(!s.signal_path_badge);
        assert_eq!(serde_json::to_value(&s).unwrap()["signalPathBadge"], false);
    }

    #[test]
    fn settings_saved_before_studio_keep_their_look_and_get_the_offer() {
        let old: Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert_eq!((old.theme, old.accent.as_str()), (ThemeMode::Dark, "ivory"));
        assert!(!old.follow_system && !old.new_look_offered && !old.tonearm_seek);
        assert_eq!(old.record_motion, RecordMotion::Off);
        let old: Settings = serde_json::from_str(r#"{"theme":"midnight","accent":"sage"}"#).unwrap();
        assert_eq!((old.theme, old.accent.as_str(), old.new_look_offered), (ThemeMode::Midnight, "sage", false));
        // A fresh install is on Studio and is never offered it.
        let new = Settings::default();
        assert_eq!(new.theme, ThemeMode::Studio);
        assert!(new.new_look_offered);
        assert!(DEVICE_SETTINGS.contains(&"newLookOffered"));
        let p: SettingsPatch = serde_json::from_str(r#"{"theme":"studioBlack","recordMotion":"both","tonearmSeek":false}"#).unwrap();
        let mut s = Settings::default();
        s.apply(&p).unwrap();
        assert_eq!((s.theme, s.record_motion, s.tonearm_seek), (ThemeMode::StudioBlack, RecordMotion::Both, false));
    }

    #[test]
    fn readout_face_and_cover_light_default_on_and_take_patches() {
        let s = Settings::default();
        assert!(s.readout_face);
        assert_eq!(s.cover_light, CoverLight::On);
        // Saved before they existed: both on.
        let old: Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert!(old.readout_face);
        assert_eq!(old.cover_light, CoverLight::On);
        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r#"{"readoutFace":false,"coverLight":"less"}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.readout_face);
        assert_eq!(s.cover_light, CoverLight::Less);
        assert_eq!(serde_json::to_value(&s).unwrap()["coverLight"], "less");
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"coverLight":"bright"}"#).is_err());
    }

    #[test]
    fn theme_settings_default_validate_and_sync() {
        let s = Settings::default();
        assert_eq!((s.theme, s.accent.as_str(), s.theme_file.is_none()), (ThemeMode::Studio, "brass", true));
        assert!(s.follow_system && s.new_look_offered && s.tonearm_seek);
        assert_eq!(s.record_motion, RecordMotion::Full);
        for k in ["theme", "accent", "themeFile", "followSystem", "recordMotion", "tonearmSeek", "readoutFace", "coverLight"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k}");
        }

        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r##"{"theme":"system","accent":"#a1b2c3"}"##).unwrap();
        s.apply(&p).unwrap();
        assert_eq!((s.theme, s.accent.as_str()), (ThemeMode::System, "#A1B2C3"));
        let p: SettingsPatch = serde_json::from_str(r#"{"accent":"purple"}"#).unwrap();
        assert!(matches!(s.apply(&p), Err(AppError::Invalid(_))));
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"theme":"neon"}"#).is_err());

        // A theme file is held whole; null clears it; a bad one is refused.
        let p: SettingsPatch = serde_json::from_str(
            r##"{"themeFile":{"file":"a.json","name":"A","base":"light","tokens":{"color-accent":"#112233"}}}"##,
        )
        .unwrap();
        s.apply(&p).unwrap();
        assert_eq!(s.theme_file.as_ref().map(|t| t.name.as_str()), Some("A"));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["themeFile"]["tokens"]["color-accent"], "#112233");
        let p: SettingsPatch = serde_json::from_str(r#"{"accent":"sky"}"#).unwrap();
        assert_eq!(p.theme_file, None);
        s.apply(&p).unwrap();
        assert!(s.theme_file.is_some());
        let p: SettingsPatch = serde_json::from_str(r#"{"themeFile":null}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(s.theme_file.is_none());
        let p: SettingsPatch = serde_json::from_str(
            r#"{"themeFile":{"file":"b.json","name":"B","base":"dark","tokens":{"color-bg-base":"url(x)"}}}"#,
        )
        .unwrap();
        assert!(matches!(s.apply(&p), Err(AppError::Invalid(m)) if m.contains("url()")));
        assert!(s.theme_file.is_none());
    }

    #[test]
    fn hand_edited_theme_values_fall_back() {
        let mut s: Settings = serde_json::from_str(
            r#"{"accent":"neon","themeFile":{"file":"b.json","name":"B","base":"dark","tokens":{"font-family":"x"}}}"#,
        )
        .unwrap();
        s.clamp();
        assert_eq!(s.accent, "ivory");
        assert!(s.theme_file.is_none());
    }

    #[test]
    fn new_installs_start_on_index_and_older_settings_stay_classic() {
        let new = Settings::default();
        assert_eq!(new.layout.frame, "index");
        assert!(new.layout_offered, "a new install isn't offered what it already has");
        // Settings saved before layouts had frames: Classic, with the one-time offer.
        let old: Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert_eq!(old.layout, crate::themes::Layout::default());
        assert_eq!(old.layout.frame, "classic");
        assert!(!old.layout_offered);
        let old: Settings = serde_json::from_str(r#"{"layout":{"sidebarSide":"right"}}"#).unwrap();
        assert_eq!((old.layout.frame.as_str(), old.layout.sidebar_side.as_str()), ("classic", "right"));
        assert!(DEVICE_SETTINGS.contains(&"layoutOffered") && NOT_EXPORTED.contains(&"layoutOffered"));
        let mut s = old;
        s.apply(&serde_json::from_str(r#"{"layoutOffered":true}"#).unwrap()).unwrap();
        assert!(s.layout_offered);
        // The Turntable column width: medium, this device only, presets only.
        assert_eq!(s.turntable_column, ColumnSize::Medium);
        assert!(DEVICE_SETTINGS.contains(&"turntableColumn"));
        s.apply(&serde_json::from_str(r#"{"turntableColumn":"large"}"#).unwrap()).unwrap();
        assert_eq!(s.turntable_column, ColumnSize::Large);
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"turntableColumn":"huge"}"#).is_err());
        // Deck's source key labels ride in the layout (synced), on by default.
        assert!(Settings::default().layout.deck_labels);
        s.apply(&serde_json::from_str(r#"{"layout":{"frame":"deck","deckLabels":false}}"#).unwrap()).unwrap();
        assert!(!s.layout.deck_labels && s.layout.frame == "deck");
        // Gatefold's page turn rides in the layout too, on by default.
        assert!(Settings::default().layout.page_turn);
        s.apply(&serde_json::from_str(r#"{"layout":{"frame":"gatefold","pageTurn":false}}"#).unwrap()).unwrap();
        assert!(!s.layout.page_turn);
        // Console: columns, sort and pane widths, this device only, checked and clamped.
        for k in ["consoleColumns", "consoleSort", "consoleTree", "consoleDetails"] {
            assert!(DEVICE_SETTINGS.contains(&k));
        }
        assert_eq!(s.console_columns, CONSOLE_DEFAULT_COLUMNS);
        s.apply(&serde_json::from_str(r#"{"consoleColumns":["plays","artist","plays"],"consoleSort":"-year","consoleTree":9999,"consoleDetails":10}"#).unwrap())
            .unwrap();
        assert_eq!(s.console_columns, ["plays", "artist"]);
        assert_eq!(s.console_sort, "-year");
        assert_eq!((s.console_tree, s.console_details), (CONSOLE_TREE_MAX, CONSOLE_DETAILS_MIN));
        assert!(s.apply(&serde_json::from_str(r#"{"consoleColumns":["mood"]}"#).unwrap()).is_err());
        assert!(s.apply(&serde_json::from_str(r#"{"consoleSort":"mood"}"#).unwrap()).is_err());
        s.apply(&serde_json::from_str(r#"{"consoleSort":""}"#).unwrap()).unwrap();
        assert_eq!(s.console_sort, "");
    }

    #[test]
    fn layout_and_look_settings() {
        let mut s = Settings::default();
        assert_eq!(s.layout, crate::themes::Layout::index());
        assert!(s.show_look_builder && !s.look_step_done);
        // The look travels; the layout stays with the screen it was made for.
        assert!(FORM_FACTOR_ONLY.contains(&"layout") && SYNCED_SETTINGS.contains(&"showLookBuilder"));
        for look in ["theme", "accent", "themeFile", "coverLight", "readoutFace"] {
            assert!(SYNCED_SETTINGS.contains(&look), "{look} syncs");
        }
        assert!(DEVICE_SETTINGS.contains(&"lookStepDone"));
        let p: SettingsPatch = serde_json::from_str(r#"{"layout":{"sidebarSide":"right","quickAccess":6},"showLookBuilder":false,"lookStepDone":true}"#).unwrap();
        s.apply(&p).unwrap();
        assert_eq!((s.layout.sidebar_side.as_str(), s.layout.quick_access), ("right", 6));
        assert!(!s.show_look_builder && s.look_step_done);
        // A layout with an unknown choice is refused and the old one stays.
        let p: SettingsPatch = serde_json::from_str(r#"{"layout":{"playerButtons":["rocket"]}}"#).unwrap();
        assert!(matches!(s.apply(&p), Err(AppError::Invalid(m)) if m.contains("playerButtons")));
        assert_eq!(s.layout.sidebar_side, "right");
        // A look held whole in themeFile is checked too.
        let p: SettingsPatch = serde_json::from_str(
            r#"{"themeFile":{"file":"d.platter-look","name":"D","base":"dark","tokens":{},"fonts":{"text":"comic"}}}"#,
        )
        .unwrap();
        assert!(s.apply(&p).is_err());
        // Frames: a known one is taken, an unknown one refused.
        let p: SettingsPatch = serde_json::from_str(r#"{"layout":{"frame":"index","transport":"bottom"}}"#).unwrap();
        s.apply(&p).unwrap();
        assert_eq!((s.layout.frame.as_str(), s.layout.transport.as_str()), ("index", "bottom"));
        let p: SettingsPatch = serde_json::from_str(r#"{"layout":{"frame":"cinema"}}"#).unwrap();
        assert!(matches!(s.apply(&p), Err(AppError::Invalid(m)) if m.contains("layout.frame")));
        assert_eq!(s.layout.frame, "index");
        // A hand-edited layout falls back to Classic.
        let mut s: Settings = serde_json::from_str(r#"{"layout":{"headerStyle":"huge"}}"#).unwrap();
        s.clamp();
        assert_eq!(s.layout, crate::themes::Layout::default());
    }

    #[test]
    fn library_settings_default_check_their_values_and_reach_the_library() {
        let s = Settings::default();
        assert!(s.libraries.is_empty(), "only the main library until more are chosen");
        assert_eq!(s.server_view, "all");
        assert!(DEVICE_SETTINGS.contains(&"libraries") && DEVICE_SETTINGS.contains(&"serverView"));
        let (db, _d) = db();
        let live = Live::default();
        let mut s = load(&db);
        s.apply(&serde_json::from_str(r#"{"libraries":["machine-b/5"," machine-b/5 ","home/2"],"serverView":"0a1b2c3d"}"#).unwrap())
            .unwrap();
        assert_eq!(s.libraries, ["machine-b/5", "home/2"]);
        publish(&s, &live, &db);
        assert_eq!(db.server_view(), crate::db::merge::ServerView::Server("0a1b2c3d".into()));
        for bad in [r#"{"libraries":["not a library"]}"#, r#"{"serverView":"x"}"#] {
            assert!(s.apply(&serde_json::from_str(bad).unwrap()).is_err(), "{bad}");
        }
        assert_eq!(s.libraries.len(), 2, "a refused change keeps what was there");
        s.apply(&serde_json::from_str(r#"{"serverView":"all"}"#).unwrap()).unwrap();
        publish(&s, &live, &db);
        assert_eq!(db.server_view(), crate::db::merge::ServerView::All);
    }

    #[test]
    fn plex_edit_settings_default_on_and_travel() {
        let s = Settings::default();
        assert!(s.plex_edit_show && s.plex_edit_lock && s.plex_edit_match_unreleased);
        for k in ["plexEditShow", "plexEditLock", "plexEditMatchUnreleased"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k}");
        }
        let mut s = s;
        s.apply(&SettingsPatch { plex_edit_lock: Some(false), plex_edit_match_unreleased: Some(false), ..Default::default() }).unwrap();
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["plexEditLock"], false);
        assert_eq!(v["plexEditMatchUnreleased"], false);
        assert_eq!(v["plexEditShow"], true);
    }

    #[test]
    fn release_radar_settings_defaults_choices_and_where_they_live() {
        let s = Settings::default();
        assert!(!s.release_radar && s.radar_notify, "the radar asks MusicBrainz, so it starts off; its notifications follow it");
        // Following is the ask: a followed artist's new albums are got unless
        // the user says just show them. Nothing is asked for without a follow.
        assert!(s.follow_get && s.follow_singles, "new songs too: albums, EPs and singles of followed artists");
        assert!(s.follow_recent, "and what came out just before the follow");
        // The old singles switch (off by default) is left behind, so everyone gets singles once.
        let old: Settings = serde_json::from_str(r#"{"followGetSingles":false}"#).unwrap();
        assert!(old.follow_singles);
        assert_eq!(s.auto_request_cap, 3);
        for k in ["releaseRadar", "radarNotify", "followGet", "followSingles", "followRecent", "autoRequestCap"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let mut s = s;
        s.apply(&serde_json::from_str(r#"{"releaseRadar":false,"radarNotify":false,"followGet":false,"followSingles":true,"followRecent":false,"autoRequestCap":5}"#).unwrap())
            .unwrap();
        assert!(!s.release_radar && !s.radar_notify && !s.follow_get && s.follow_singles && !s.follow_recent);
        assert_eq!(s.auto_request_cap, 5);
        assert!(s.apply(&serde_json::from_str(r#"{"autoRequestCap":4}"#).unwrap()).is_err());
        assert_eq!(s.auto_request_cap, 5, "a refused limit keeps the old one");
        // A hand-edited stored limit falls back to the default.
        let stored: Settings = serde_json::from_str(r#"{"autoRequestCap":99}"#).unwrap();
        let mut stored = stored;
        stored.clamp();
        assert_eq!(stored.auto_request_cap, 3);
    }

    #[test]
    fn identify_by_sound_settings_defaults_and_where_they_live() {
        use crate::soundid::Scope;
        let s = Settings::default();
        assert!(!s.identify_by_sound, "off until the user turns it on");
        assert_eq!(s.sound_id_scope, Scope::Untagged);
        assert!(!s.sound_id_options().on);
        assert!(DEVICE_SETTINGS.contains(&"identifyBySound") && DEVICE_SETTINGS.contains(&"soundIdScope"), "per device");
        let mut s = s;
        s.apply(&serde_json::from_str(r#"{"identifyBySound":true,"soundIdScope":"all"}"#).unwrap()).unwrap();
        assert!(s.identify_by_sound);
        assert_eq!(s.sound_id_options(), crate::soundid::Options { on: true, scope: Scope::All });
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["soundIdScope"], "all");
        // Going offline stops it without changing the setting.
        s.go_offline = true;
        assert!(!s.sound_id_options().on && s.identify_by_sound);
        // Older stored settings without the fields get the defaults.
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(!old.identify_by_sound);
        assert_eq!(old.sound_id_scope, Scope::Untagged);
    }

    #[test]
    fn discover_settings_defaults_and_where_they_live() {
        let s = Settings::default();
        assert!(s.catalogue_search, "search finds music you don't have by default (Adam's choice)");
        assert!(!s.fans_also_like_catalogue && !s.home_new_to_you, "they ask other services (safe defaults)");
        assert!(s.dismissed_artists.is_empty());
        assert_eq!(s.catalogue_source, "lidarr");
        assert!(!s.ask_before_get);
        assert!(s.lidarr_tap_to_get && s.lidarr_prefer_fastest && s.lidarr_play_arriving, "tap to get and play is on by default");
        assert_eq!(s.get_albums_kinds, ["studio"]);
        for k in ["catalogueSearch", "fansAlsoLikeCatalogue", "homeNewToYou", "dismissedArtists", "catalogueSource", "askBeforeGet", "getAlbumsKinds", "lidarrTapToGet", "lidarrPreferFastest", "lidarrPlayArriving"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let mut s = s;
        let a = "11111111-2222-3333-4444-555555555555";
        s.apply(
            &serde_json::from_value(serde_json::json!({
                "catalogueSearch": false, "fansAlsoLikeCatalogue": false, "homeNewToYou": false,
                "dismissedArtists": [{"mbid": a, "name": "Rue"}, {"mbid": a.to_uppercase(), "name": "Rue again"}, {"mbid": "nope", "name": "X"}]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(!s.catalogue_search && !s.fans_also_like_catalogue && !s.home_new_to_you);
        assert_eq!(s.dismissed_artists.len(), 1, "one entry per artist, real ids only");
        assert_eq!(s.dismissed_artists[0].mbid, a);
        s.apply(&serde_json::from_value(serde_json::json!({"catalogueSource": "musicbrainz", "askBeforeGet": true, "getAlbumsKinds": ["live", "bogus", "EP"]})).unwrap())
            .unwrap();
        assert_eq!(s.catalogue_source, "musicbrainz");
        assert!(s.ask_before_get);
        assert_eq!(s.get_albums_kinds, ["ep", "live"], "known kinds only, in order");
        assert!(s.apply(&serde_json::from_value(serde_json::json!({"catalogueSource": "elsewhere"})).unwrap()).is_err());
        s.apply(&serde_json::from_value(serde_json::json!({"getAlbumsKinds": []})).unwrap()).unwrap();
        assert_eq!(s.get_albums_kinds, ["studio"], "none ticked means studio albums");
    }

    #[test]
    fn the_discography_chip_sort_and_view_are_kept_on_this_device() {
        let mut s = Settings::default();
        assert_eq!((s.discography_chip.as_str(), s.discography_sort.as_str(), s.discography_reverse, s.discography_view.as_str()), ("popular", "date", false, "list"));
        for k in ["discographyChip", "discographySort", "discographyReverse", "discographyView"] {
            assert!(DEVICE_SETTINGS.contains(&k) && !SYNCED_SETTINGS.contains(&k), "{k} is this device only");
        }
        let patch = |v: serde_json::Value| serde_json::from_value::<SettingsPatch>(v).unwrap();
        s.apply(&patch(serde_json::json!({"discographyChip": "singlesEps", "discographySort": "name", "discographyReverse": true, "discographyView": "grid"}))).unwrap();
        assert_eq!((s.discography_chip.as_str(), s.discography_sort.as_str(), s.discography_reverse, s.discography_view.as_str()), ("singlesEps", "name", true, "grid"));
        s.apply(&patch(serde_json::json!({"discographyChip": "custom:B-sides"}))).unwrap();
        assert_eq!(s.discography_chip, "custom:B-sides", "the user's own sections too");
        for bad in [serde_json::json!({"discographyChip": "everything"}), serde_json::json!({"discographySort": "plays"}), serde_json::json!({"discographyView": "wall"})] {
            assert!(s.clone().apply(&patch(bad.clone())).is_err(), "{bad}");
        }
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.discography_chip, "popular", "settings saved before it get the default");
    }

    #[test]
    fn crates_and_their_album_shelves_are_on_and_synced() {
        let s = Settings::default();
        assert!(s.show_crates && s.crate_shelves);
        for k in ["showCrates", "crateShelves"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.show_crates && old.crate_shelves, "older settings files get the defaults");
        let mut s = s;
        s.apply(&serde_json::from_str(r#"{"showCrates":false,"crateShelves":false}"#).unwrap()).unwrap();
        assert!(!s.show_crates && !s.crate_shelves);
    }

    #[test]
    fn the_diary_is_kept_and_filled_but_stays_on_this_device() {
        let s = Settings::default();
        assert!(s.keep_diary && s.diary_auto && !s.sync_diary);
        assert!(!s.sync_config().groups.diary, "the diary isn't synced by default");
        for k in ["keepDiary", "diaryAuto"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        assert!(!SYNCED_SETTINGS.contains(&"syncDiary"), "each device opts in to syncing the diary");
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.keep_diary && old.diary_auto && !old.sync_diary, "older settings files get the defaults");
        let mut s = s;
        s.apply(&serde_json::from_str(r#"{"syncDiary":true}"#).unwrap()).unwrap();
        assert!(s.sync_config().groups.diary);
        let live = Live::default();
        let (db, _dir) = db();
        publish(&s, &live, &db);
        assert!(live.diary.on.load(Ordering::Relaxed) && live.diary.auto.load(Ordering::Relaxed));
        s.apply(&serde_json::from_str(r#"{"keepDiary":false}"#).unwrap()).unwrap();
        assert!(!s.sync_config().groups.diary, "no diary, nothing to sync");
        publish(&s, &live, &db);
        assert!(!live.diary.on.load(Ordering::Relaxed) && !live.diary.auto.load(Ordering::Relaxed));
    }

    #[test]
    fn vinyl_sides_show_and_flip_pause_waits_to_be_asked_for() {
        let s = Settings::default();
        assert!(s.show_vinyl_sides && !s.flip_pause);
        for k in ["showVinylSides", "flipPause"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.show_vinyl_sides && !old.flip_pause, "older settings files get the defaults");
        let mut s = s;
        s.apply(&serde_json::from_str(r#"{"showVinylSides":false,"flipPause":true}"#).unwrap()).unwrap();
        assert!(!s.show_vinyl_sides && s.flip_pause);
    }

    #[test]
    fn sleeve_notes_settings_are_on_synced_and_reach_the_service() {
        let mut s = Settings::default();
        assert!(s.show_sleeve_notes && s.sleeve_lookups, "both on");
        for k in ["showSleeveNotes", "sleeveLookups"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.show_sleeve_notes && old.sleeve_lookups, "older settings files get the defaults");
        let (db, _d) = db();
        let live = Live::default();
        publish(&s, &live, &db);
        assert!(live.sleeve.show.load(Ordering::Relaxed) && live.sleeve.online.load(Ordering::Relaxed));
        s.apply(&serde_json::from_str(r#"{"sleeveLookups":false}"#).unwrap()).unwrap();
        publish(&s, &live, &db);
        assert!(live.sleeve.show.load(Ordering::Relaxed) && !live.sleeve.online.load(Ordering::Relaxed));
        // Go offline stops the lookups whatever the setting says.
        s.apply(&serde_json::from_str(r#"{"sleeveLookups":true,"goOffline":true}"#).unwrap()).unwrap();
        publish(&s, &live, &db);
        assert!(!live.sleeve.online.load(Ordering::Relaxed));
        s.apply(&serde_json::from_str(r#"{"goOffline":false,"showSleeveNotes":false}"#).unwrap()).unwrap();
        publish(&s, &live, &db);
        assert!(!live.sleeve.show.load(Ordering::Relaxed) && !live.sleeve.online.load(Ordering::Relaxed), "hidden notes look nothing up");
    }

    #[test]
    fn physical_collection_settings_defaults_and_where_they_live() {
        let s = Settings::default();
        assert!(s.show_physical_collection, "on");
        assert!(!s.shelf_missing_list, "off until the user turns it on");
        for k in ["showPhysicalCollection", "shelfMissingList"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        let mut s = s;
        s.apply(&serde_json::from_str(r#"{"showPhysicalCollection":false,"shelfMissingList":true}"#).unwrap()).unwrap();
        assert!(!s.show_physical_collection && s.shelf_missing_list);
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.show_physical_collection && !old.shelf_missing_list);
    }

    #[test]
    fn play_history_settings_are_on_synced_and_round_trip() {
        let mut s = Settings::default();
        assert!(s.include_plex_history && s.include_tautulli_history && s.include_lastfm_history);
        assert!(s.tautulli_url.is_empty(), "Tautulli is off until set up");
        for k in ["includePlexHistory", "includeTautulliHistory", "includeLastfmHistory", "tautulliUrl"] {
            assert!(SYNCED_SETTINGS.contains(&k), "{k} is synced");
        }
        s.apply(
            &serde_json::from_str(
                r#"{"includePlexHistory":false,"includeTautulliHistory":false,"includeLastfmHistory":false,"tautulliUrl":" http://10.20.30.40:8181/ "}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!s.include_plex_history && !s.include_tautulli_history && !s.include_lastfm_history);
        assert_eq!(s.tautulli_url, "http://10.20.30.40:8181");
        assert!(s.apply(&serde_json::from_str(r#"{"tautulliUrl":"tautulli"}"#).unwrap()).is_err());
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s, "saved and read back");
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.include_plex_history && old.include_tautulli_history && old.include_lastfm_history, "older settings read as on");
    }

    #[test]
    fn pins_in_library_is_on_and_synced() {
        let mut s = Settings::default();
        assert!(s.pins_in_library);
        assert!(SYNCED_SETTINGS.contains(&"pinsInLibrary"));
        s.apply(&serde_json::from_str(r#"{"pinsInLibrary":false}"#).unwrap()).unwrap();
        assert!(!s.pins_in_library);
        assert!(serde_json::from_str::<Settings>("{}").unwrap().pins_in_library, "older settings read as on");
    }

    #[test]
    fn pronunciation_and_translation_settings() {
        let mut s = Settings::default();
        assert!(!s.show_pronunciation && s.translation_service.is_empty() && s.translate_to == "en");
        assert!(SYNCED_SETTINGS.contains(&"showPronunciation") && SYNCED_SETTINGS.contains(&"translateTo"));
        assert!(DEVICE_SETTINGS.contains(&"translationService"), "a service can be on this computer only");
        for bad in [r#"{"translationService":"translate.example.com"}"#, r#"{"translateTo":"English"}"#] {
            assert!(s.apply(&serde_json::from_str(bad).unwrap()).is_err(), "{bad}");
        }
        s.apply(&serde_json::from_str(r#"{"showPronunciation":true,"translationService":"https://tr.example.com/","translateTo":"pt"}"#).unwrap())
            .unwrap();
        assert!(s.show_pronunciation);
        assert_eq!((s.translation_service.as_str(), s.translate_to.as_str()), ("https://tr.example.com", "pt"));
        s.apply(&serde_json::from_str(r#"{"translationService":"  "}"#).unwrap()).unwrap();
        assert!(s.translation_service.is_empty(), "blank turns it off");
    }

    #[test]
    fn spine_width_by_tracks_is_on_and_this_device_only() {
        let mut s = Settings::default();
        assert!(s.spine_width_by_tracks);
        assert!(DEVICE_SETTINGS.contains(&"spineWidthByTracks") && !SYNCED_SETTINGS.contains(&"spineWidthByTracks"));
        s.apply(&serde_json::from_str(r#"{"spineWidthByTracks":false}"#).unwrap()).unwrap();
        assert!(!s.spine_width_by_tracks);
        assert!(serde_json::from_str::<Settings>("{}").unwrap().spine_width_by_tracks, "older settings read as on");
    }

    #[test]
    fn allow_automation_is_off_on_this_device_and_opens_the_control_api() {
        let mut s = Settings::default();
        assert!(!s.allow_automation, "automation is opt-in");
        assert!(DEVICE_SETTINGS.contains(&"allowAutomation") && !SYNCED_SETTINGS.contains(&"allowAutomation"));
        s.apply(&serde_json::from_str(r#"{"allowAutomation":true}"#).unwrap()).unwrap();
        let live = Live::default();
        let (db, _d) = db();
        publish(&s, &live, &db);
        let c = live.deck.get();
        assert!(c.automation && !c.enabled && c.listening(), "the port opens for automation alone");
    }

    #[test]
    fn dlna_devices_show_by_default_and_follow_the_setting() {
        let mut s = Settings::default();
        assert!(s.show_dlna_devices);
        assert!(SYNCED_SETTINGS.contains(&"showDlnaDevices"));
        let live = Live::default();
        let (db, _d) = db();
        publish(&s, &live, &db);
        assert!(live.remote.show_dlna());
        s.apply(&serde_json::from_str(r#"{"showDlnaDevices":false}"#).unwrap()).unwrap();
        publish(&s, &live, &db);
        assert!(!live.remote.show_dlna(), "off stops the search");
    }

    fn stored(db: &DbHandle, json: &str) {
        db.write(|c| kv_set(c, KEY, json)).unwrap();
    }

    #[test]
    fn one_bad_setting_keeps_the_others_and_the_raw_value_is_kept_aside() {
        let (db, _dir) = db();
        let raw = r##"{"theme":"neon","downloadLimitGb":77,"accent":"#A1B2C3","reportToPlex":false}"##;
        stored(&db, raw);
        let s = try_load(&db).unwrap();
        // The bad one takes the default for saved settings (Classic dark, as before Studio).
        assert_eq!(s.theme, ThemeMode::Dark, "the bad one takes its default");
        assert_eq!((s.download_limit_gb, s.accent.as_str(), s.report_plays), (77, "#A1B2C3", false));
        assert_eq!(db.read(|c| kv_get(c, UNREADABLE_KEY)).unwrap().as_deref(), Some(raw));
        // Not JSON at all: defaults, and the raw text is still kept.
        stored(&db, "{\"theme\": ");
        assert_eq!(try_load(&db).unwrap(), load(&db));
        assert_eq!(db.read(|c| kv_get(c, UNREADABLE_KEY)).unwrap().as_deref(), Some("{\"theme\": "));
    }

    #[tokio::test]
    async fn a_settings_read_error_never_saves_defaults_over_real_settings() {
        let (db, _dir) = db();
        let st = SettingsState::new(db.clone(), Live::default());
        let p: SettingsPatch = serde_json::from_str(r#"{"downloadLimitGb":64}"#).unwrap();
        st.set(p).await.unwrap();
        let saved = db.read(|c| kv_get(c, KEY)).unwrap();
        db.write(|c| Ok(c.execute_batch("ALTER TABLE kv RENAME TO kv_away")?)).unwrap();
        assert!(try_load(&db).is_err());
        let p: SettingsPatch = serde_json::from_str(r#"{"reportToPlex":false}"#).unwrap();
        assert!(st.set(p).await.is_err(), "the change is refused, not saved over defaults");
        assert!(st.modify(|s| { s.volume = 0.1; Ok(true) }).await.is_err());
        db.write(|c| Ok(c.execute_batch("ALTER TABLE kv_away RENAME TO kv")?)).unwrap();
        assert_eq!(db.read(|c| kv_get(c, KEY)).unwrap(), saved);
        assert_eq!(load(&db).download_limit_gb, 64);
    }

    #[test]
    fn phone_settings_default_save_and_stay_on_this_device() {
        let d = Settings::default();
        assert!(!d.phone_mobile_downloads && d.phone_haptics);
        assert_eq!((d.phone_keep_recent, d.phone_mobile_quality), (50, MobileQuality::Auto));
        for k in ["phoneMobileDownloads", "phoneKeepRecent", "phoneMobileQuality", "phoneHaptics"] {
            assert!(DEVICE_SETTINGS.contains(&k) && !SYNCED_SETTINGS.contains(&k), "{k} is this device only");
        }
        let mut s = Settings::default();
        let p: SettingsPatch =
            serde_json::from_str(r#"{"phoneMobileDownloads":true,"phoneKeepRecent":250,"phoneMobileQuality":"192","phoneHaptics":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(s.phone_mobile_downloads && !s.phone_haptics);
        assert_eq!((s.phone_keep_recent, s.phone_mobile_quality), (250, MobileQuality::Kbps192));
        let wire = serde_json::to_value(&s).unwrap();
        assert_eq!(wire["phoneMobileQuality"], "192");
        assert!(s.apply(&SettingsPatch { phone_keep_recent: Some(7), ..Default::default() }).is_err(), "only the listed counts");
        assert_eq!(s.phone_keep_recent, 250);
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"phoneMobileQuality":"999"}"#).is_err());
        // Saved settings from before the phone keep their defaults.
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.phone_keep_recent, 50);
    }

    #[test]
    fn widget_song_stays_on_this_device_and_reaches_the_widgets() {
        let d = Settings::default();
        assert!(d.phone_widget_song, "on by default");
        assert!(d.platform().widget_song);
        assert!(DEVICE_SETTINGS.contains(&"phoneWidgetSong") && !SYNCED_SETTINGS.contains(&"phoneWidgetSong"));
        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r#"{"phoneWidgetSong":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.phone_widget_song);
        assert!(!s.platform().widget_song, "the widgets hear about it");
        assert_eq!(serde_json::to_value(&s).unwrap()["phoneWidgetSong"], false);
    }

    #[test]
    fn carplay_settings_default_on_and_stay_on_this_device() {
        let d = Settings::default();
        assert!(d.carplay_resume && d.carplay_offline_downloads);
        for k in ["carplayResume", "carplayOfflineDownloads"] {
            assert!(DEVICE_SETTINGS.contains(&k) && !SYNCED_SETTINGS.contains(&k), "{k} is this device only");
        }
        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r#"{"carplayResume":false,"carplayOfflineDownloads":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.carplay_resume && !s.carplay_offline_downloads);
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.carplay_resume && old.carplay_offline_downloads, "saved settings from before CarPlay keep the defaults");
    }

    #[test]
    fn words_in_the_car_start_in_the_car_and_stay_on_this_device() {
        let d = Settings::default();
        assert_eq!(d.carplay_words, CarWords::Car);
        assert_eq!(d.platform().car_words, CarWords::Car);
        assert!(DEVICE_SETTINGS.contains(&"carplayWords") && !SYNCED_SETTINGS.contains(&"carplayWords"));
        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r#"{"carplayWords":"always"}"#).unwrap();
        s.apply(&p).unwrap();
        assert_eq!(s.platform().car_words, CarWords::Always, "the phone hears about it");
        assert_eq!(serde_json::to_value(&s).unwrap()["carplayWords"], "always");
        let p: SettingsPatch = serde_json::from_str(r#"{"carplayWords":"off"}"#).unwrap();
        s.apply(&p).unwrap();
        assert_eq!(s.carplay_words, CarWords::Off);
        assert!(serde_json::from_str::<SettingsPatch>(r#"{"carplayWords":"sometimes"}"#).is_err());
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.carplay_words, CarWords::Car, "saved settings from before keep the default");
    }

    #[test]
    fn siri_dislike_hides_by_default_and_is_synced() {
        assert!(Settings::default().siri_dislike_hides);
        assert!(SYNCED_SETTINGS.contains(&"siriDislikeHides") && !DEVICE_SETTINGS.contains(&"siriDislikeHides"));
        let mut s = Settings::default();
        let p: SettingsPatch = serde_json::from_str(r#"{"siriDislikeHides":false}"#).unwrap();
        s.apply(&p).unwrap();
        assert!(!s.siri_dislike_hides);
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.siri_dislike_hides, "saved settings from before keep the default");
    }

    #[test]
    fn mobile_data_auto_keeps_small_lossless_files_else_320() {
        assert_eq!(MobileQuality::Auto.cap_kbps(true, 1000), None);
        assert_eq!(MobileQuality::Auto.cap_kbps(true, 2300), Some(320));
        assert_eq!(MobileQuality::Auto.cap_kbps(false, 256), Some(320));
        assert_eq!(MobileQuality::Original.cap_kbps(true, 4600), None);
        assert_eq!(MobileQuality::Kbps128.cap_kbps(true, 900), Some(128));
    }

    #[test]
    fn request_rules_keep_one_real_rule_per_person() {
        use crate::asks::Rule;
        let r = |u: &str, rule| RequestRule { user_id: u.into(), rule };
        let got = tidy_request_rules(&[r("101", Rule::Off), r(" 102 ", Rule::Straight), r("101", Rule::Straight), r("103", Rule::Ask), r("x9", Rule::Off), r("", Rule::Off)]);
        assert_eq!(got, vec![r("102", Rule::Straight), r("101", Rule::Straight)]);
        let mut s = Settings::default();
        assert!(s.requests_from_others && s.request_group_notices && s.request_weekly_limit == 20);
        s.apply(&SettingsPatch { request_weekly_limit: Some(7), ..Default::default() }).unwrap_err();
        s.apply(&SettingsPatch { request_weekly_limit: Some(50), request_rules: Some(vec![r("101", Rule::Off)]), ..Default::default() }).unwrap();
        assert_eq!((s.request_weekly_limit, s.request_rules.len()), (50, 1));
    }

    #[test]
    fn the_build_says_what_kind_of_device_it_is() {
        assert_eq!(FORM, if cfg!(mobile) { "phone" } else { "desktop" });
    }
}
