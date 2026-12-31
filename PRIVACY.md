# Privacy

Short version: your library and what you listen to stay between your computer
and your own Plex server.

## Who the app talks to

- Your Plex server, for browsing, streaming, artwork, and reporting plays and
  progress (so your other Plex apps stay in sync).
- Your other Plex servers and servers shared with you, only for the libraries
  you include in Settings (and to list their libraries while Settings is
  open). Plays, likes and playlists for their songs go to the server that
  has the file.
- plex.tv, to sign in (a PIN flow in your browser), to look up your
  server's addresses, to list your other Plex players, to list and switch
  Plex Home users, to read your account's device list, and to publish this
  computer's local addresses for your other Platter computers (see below).
- GitHub, to check for and download app updates.
- Wikipedia and Wikidata, for artist bios and facts (off until you turn it
  on in Settings or the Get started guide). The request carries the artist's name or
  MusicBrainz id, nothing else. The artist's website and profile links shown
  in the About dialog come from the same answer and only open, in your
  browser, when you click one.
- Last.fm, Fanart.tv and TheAudioDB, only if you enter your own API key for
  them in Settings. They get the artist's name or MusicBrainz id and your key.
  Their images are fetched from their own image servers.
- Photos of artists you don't have (in search, Fans also like, New to you and
  their pages, once music you don't have is on): your Lidarr's own search when
  it's set up, then Wikidata's picture on Wikimedia Commons, then TheAudioDB's
  free tier when you have no key of your own. Each gets the artist's
  MusicBrainz id, nothing else.
- New to you (off until you turn it on): ListenBrainz and MusicBrainz are
  asked about the artists you play most, and ListenBrainz for the best known
  songs of those artists and of the ones it suggests. The requests carry the
  artists' MusicBrainz ids, and your ListenBrainz user token if you entered
  one. Covers come from the Cover Art Archive.
- Search for music you don't have is on unless you turn it off (Settings >
  Search). What you type goes to your Lidarr when it's set up, which asks its
  own metadata service, or to MusicBrainz when it isn't. Nothing else about you
  is sent with it.
- ListenBrainz, for an artist's most played songs worldwide (the Popular
  list; off until you turn it on in Settings or the Get started guide). The request carries
  the artist's MusicBrainz id, and your ListenBrainz user token if you choose
  to enter one.
- ListenBrainz listener numbers for an artist, when Last.fm has none (off
  until you turn it on in Settings or the Get started guide). The request carries the artist's
  MusicBrainz id.
- MusicBrainz, to find the MusicBrainz id of a featured artist who has no
  albums in your library, when you open their page. The request carries the
  artist's name, nothing else. With MusicBrainz on in Settings (it's off until you turn it on),
  it also gives an artist's members and related artists (the request carries
  their MusicBrainz id) and an album's release date and credits (the album's
  MusicBrainz release id, or its artist and title when Plex has no id).
  Unreleased albums are never looked up.
- Sleeve notes, when you open an album's Sleeve notes tab with "Look up
  credits online" on (Settings > Library). MusicBrainz is asked only while
  MusicBrainz is on in Settings: it gets the album's MusicBrainz release id,
  or its artist and album title when there's no id, and answers with the
  release, its recordings and their credits. Discogs is asked only once you
  save a Discogs token: it gets the artist and album title (a search) and
  then the Discogs release id it found, with your token in a request header.
  An album you own through a Discogs import is looked up by its release id
  alone. Answers are kept on your computer. Unreleased albums are never
  looked up. Song credits Plex keeps come from your own server.
- Deezer's public catalogue (api.deezer.com, no account), to find which songs
  are explicit when their files don't say. In the background, for each album
  with such songs, a search carries the album artist and album title, and then
  Deezer's own album id to list its songs. Nothing else goes: no song titles,
  account, server or file details. Unreleased albums are never looked up. The
  answers are kept on that device only, and your files are never changed. You
  can turn it off with "Find explicit songs online" (Settings > Library);
  marks already found stay.
- AcoustID, only if you turn on "Identify songs by sound" in Settings (it is
  off by default). Platter makes an audio fingerprint of a song on your
  computer and sends the fingerprint and the song's length in seconds,
  nothing else: no file, name, tag or account details. It goes with the app's
  AcoustID key, or your own if you enter one. The answer names the
  MusicBrainz recording the song sounds like.
- ntfy.sh (or your own ntfy server), only during a listening session. It
  carries the session's sealed messages; see Listening sessions below.
- ntfy.sh, ntfy.envs.net and ntfy.adminforge.de (public ntfy servers), for
  your own devices and the Bridge reaching each other away from home. The
  same sealed messages go to all three, so one of them turning your home's
  address away doesn't cut you off. They see random topic names and sealed
  text they can't read, and the address you connect from, like any website.
  If you set your own ntfy server, only that one is used.
- Apple's iTunes Search, only when you copy a public link for a song or album
  from a Share menu (off until you turn on public links in Settings). The search
  carries the artist and the song or album title, nothing else. Unreleased
  music is never looked up.
- song.link: the public links Platter copies point to song.link pages.
- When you paste a music link from another app into Search, that link alone is
  sent to find out what it points at: to the iTunes or Deezer lookup for their
  own links, to the service's own page details for an artist link, and to the
  song.link API for the rest. Turn "Open music links pasted into search" off in
  Settings and a pasted link is searched as typed and sent nowhere.
- Chromecasts and AirPlay speakers on your own network. While "Show
  Chromecast and AirPlay devices" is on, the app listens for them with
  multicast DNS on the local network (nothing leaves it). When you play on a
  Chromecast, it gets the songs from your Plex server with a short-lived
  token your server hands out for this. When you play on an AirPlay speaker,
  the app sends it the audio.
- DLNA and UPnP receivers on your own network. While "Show DLNA and UPnP
  devices" is on, the app asks for them with an SSDP search on the local
  network (nothing leaves it) and reads each one's description. When you
  play on one, it gets the songs from your Plex server with the same kind of
  short-lived token, along with each song's title, artist, album and cover
  link so it can show them.
- Your other computers running Platter. While "Show this computer to my
  other devices" is on (it's off until you turn it on), the app announces itself on your
  local network with multicast DNS. The announcement holds an id for this
  install, the name you give the computer (its own computer name until you
  change it), whether it's Windows or macOS, the app version, and a short
  one-way hash of your Plex account id so your own computers recognise each
  other. It holds no token and nothing about your library or what's playing.
  The app also opens a port on its local network addresses (32520, or the
  next free one up to 32529) so your other Platter computers can start and
  control playback here. A request is only accepted when it's signed with a
  key made from the sending computer's Plex sign-in, and the request never
  contains the token itself. To check it, this computer reads your account's
  device list from plex.tv (the same list Plex shows you under authorized
  devices) and keeps only a one-way hash of each device's token, in memory.
  The app tells plex.tv those local addresses, the way Plex players
  do, so your other computers can find this one through Plex. Turning the
  setting off stops the announcement and closes the port.
- Discord, when Discord status is on (it's off until you turn it on) and the Discord app
  is open on your computer. Platter talks only to that local app, which shows
  the song title, artist, album, how far into the song you are, a cover image
  link and, for released songs, a song.link button on your Discord profile.
  Anyone who can see your profile sees these. Nothing is sent during a
  private session, while paused (unless you choose to show paused songs), or
  when the status is off. Your Plex token and server address are never part
  of it. After Discord takes a status with a cover, Platter loads Discord's
  copy of that image once from media.discordapp.net (and up to three more
  times over a minute if it isn't ready), to make sure the cover shows. That
  request carries only the image link Discord made.
- Cover Art Archive, for that cover image: it gets the album's MusicBrainz
  release id, or a MusicBrainz release group id, nothing else. Can be turned
  off in Settings. Discord then loads the image from Cover Art Archive itself.
- MusicBrainz, for that same cover when Plex has no MusicBrainz id for a
  released album: it gets the album artist and album title, once per album.
  Unreleased albums are never searched. Off with the Cover Art Archive
  setting.
- Imgur, only if you enter your own Imgur client ID in Settings. For albums
  Cover Art Archive doesn't have, the 512 px cover image is uploaded once,
  with your client ID. Nothing else about the song goes with it. Uploaded
  images are public to anyone who has the link, so unreleased covers can be
  kept off Discord (and out of uploads) in Settings. Platter doesn't delete
  uploads.
- Free image hosts that need no account, only if you turn on "Upload covers
  for unreleased songs" in Settings (it's off by default). For albums Cover
  Art Archive doesn't have, mostly unreleased ones, the cover is uploaded as
  a JPEG of at most 512 px, without an account. Nothing else about the song
  goes with it. The image is public to anyone with the link and can't be
  deleted from Platter. "Where covers are uploaded" picks the host:
  Automatic tries Litterbox (litterbox.catbox.moe, keeps it 3 days), then
  x0.at (keeps it 3 to 100 days, longer for smaller files, so about 100 days
  for a cover), then uguu.se (keeps it 3 hours), then catbox.moe (keeps it
  for good), or you can pick one of them. Platter uploads the cover again
  before its host deletes it, and to the next host if Discord can't show it,
  so one cover can end up on more than one host. Each host's own rules apply
  to what's uploaded.
- LRCLIB (lrclib.net), only if you turn on "Lyrics from LRCLIB when Plex has
  none" in Settings (it's off by default). For a song your Plex server has no
  lyrics for, it gets the artist, title, album and length. If that finds
  nothing, a search sends the artist and title only. This applies to every
  song without lyrics, unreleased ones included. Answers are kept on your
  computer for 30 days (7 days when there were none).

- LRCLIB again, only when you share a transcription: you press "Share these
  lyrics publicly" for one song and confirm in a dialog that shows exactly
  what goes. LRCLIB then gets that song's title, artist, album, length and
  the transcribed lyrics, and anyone can get them from it. Nothing is ever
  shared on its own or in bulk. Unreleased songs aren't offered unless you
  turn that on in Settings.

- A translation service you enter yourself, only if you set "Translation
  service" in Settings and press Translate under some lyrics. The lyrics
  lines and the language you picked go to that address. There's no default
  service. Pronunciation lines under lyrics are made on your computer and
  send nothing.

- Hugging Face (huggingface.co), only if you turn on "Transcribe songs
  without lyrics on this computer" and download a speech model. The model
  file is downloaded once from the whisper.cpp model repository there, and
  where the singing can be taken apart from the music (a graphics card, or
  Platter Bridge with Lyrics for every song on), a second one for that and,
  with "Listen twice for better words" on, a bigger speech model from the
  handy-computer repository there. The requests carry nothing about you or
  your music.

- GitHub (raw.githubusercontent.com), only when you pick headphones under
  "Headphone correction" in Settings. It downloads that model's profile from
  the AutoEq project, once, and keeps it on your computer. The request names
  the headphones and nothing about you or your music. Searching for a model
  happens on your computer.

- Spotify's Web API, only if you turn on "Spotify playlists from your
  account" under Library import, enter your own developer app's Client ID
  and sign in. The sign-in happens in your browser; Platter asks only to
  read your playlists, and keeps the sign-in in your computer's keychain
  until you sign out. Platter then reads your account name and your
  playlists with their songs, and nothing else. Nothing is sent back to the
  service and no audio comes from it.

Lyrics transcription runs entirely on your computer: songs are read from your
own server (or the app's cache), turned into text on this machine, and saved
in the app's data folder. No audio is sent anywhere. The text goes only to
your other devices through the sync file (when "Sync transcriptions to my
devices" and the sync file are on), and to LRCLIB for a song you choose to
share (see above).

## Friend activity and listening sessions

Friend activity reads your own Plex server: who is playing music right now
(`/status/sessions`), the music plays of the last week from the server's play
history, and the names on the server's accounts. Plex only answers these for
the server's owner, so for everyone else the panel stays empty. What it shows
(names, profile pictures, songs) stays on your computer and is read again
while the panel is open. It goes nowhere else.

What others see of you is what Plex records. While a song plays, Platter tells
your server about it, and that's what makes you show up live for the server's
owner. "Share my activity with Platter friends" is off until you turn it on,
and a private session stops it too. Songs you finish still go into Plex's
play history unless "Report plays to your server" is off (a private session
only keeps them out of Platter's own listen log), and other Plex apps the
owner uses can see that history.

The artists you follow are kept in the app's data folder on this computer,
and in the sync file if you turn that on (see below).

### Listening sessions

People in a listening session never connect to each other. Everyone
connects only to a relay, so nobody in the session, the host included,
learns anyone else's IP address. The relay is ntfy.sh, a free public ntfy
server, unless you set your own ntfy server in Settings.

What the relay sees: random topic names, and messages sealed end to end
(ChaCha20-Poly1305) that it can't read, kept for up to 12 hours on ntfy.sh.
Like any website, the relay's operator also sees the IP address each person
connects from. It never passes one person's address to another. Platter
asks ntfy.sh not to forward the messages to Firebase.

What the others in a session see: the name you choose in Settings (your
Plex name if you leave it empty), the songs playing and in the queue, and
who added each one. No email, location, computer name or picture.

The invite link holds only a random token: a session id, a secret, when it
runs out, and your relay's address if you set your own. It never holds an
IP address, a host name, a port, your Plex server's address or id, or a
token. Each link works for one person, once, and runs out after 24 hours
(you can choose 1 hour or 7 days). Removing someone takes their keys away,
and ending the session takes everyone's.

Guests play the songs from their own access to your Plex server. Platter
never sends your Plex token, your server's address or a stream link, so
someone without access to your library can't listen along. Note that your
server itself sees the address of each guest who streams from it, as it
always does for anyone you share your library with.

Platter's logs never record addresses, tokens, keys or topic names from a
session. While you host a session and Discord status is on, Discord shows
that you're in one and how many people are in it.

## Scrobbling

Scrobbling is off until you turn it on for Last.fm or ListenBrainz in
Settings. When it's on, each song you play past the halfway point (or for 4
minutes) is sent to that service with its title, artist, album, album artist,
track number, length and the time you started it, and each song that starts
is sent as "now playing". That's what shows on your profile there. Unreleased
music is left out unless you turn on "Scrobble unreleased music", and a
private session sends nothing. Plays that can't be sent right away wait on
this computer for up to two weeks.

Last.fm needs your own API key and its shared secret. Signing in opens
Last.fm's site, where you approve Platter; Last.fm then gives Platter a
session key. The key, the secret and the session key stay in your computer's
keychain and are only ever sent to Last.fm. ListenBrainz uses your user
token, kept the same way and only sent to ListenBrainz.

## Prompted playlists and the AI provider

The AI provider is None until you choose one and save its key. With
Anthropic chosen, making a prompted playlist sends Anthropic your
description, the names of your library's most used genres, styles and moods,
and the range of years in it. A second request sends the titles, artists,
albums and years of up to 150 songs that fit, so it can pick and order them.
Unreleased music is never sent, and nothing is sent until you press Make
rules. The key stays in your computer's keychain and is only sent to
Anthropic. Anthropic's own terms cover what it does with requests.

## Hidden songs, bookmarks and smart playlists

Hidden songs and artists, bookmarks and smart playlists kept by Platter are
stored on this computer, and in the sync file when you turn that on. Smart
playlists whose rules Plex can hold are saved in Plex, like any playlist.

Some optional features planned for later will talk to other services, but
only once you turn them on. Examples are Lidarr and Tautulli. Each one is
off until you set it up, and this file will list exactly what each one sends.

## Listening diary

The listening diary is kept on this computer. Each entry holds the album,
the date, how much of it you played, this computer's name and the audio
output's name, and the rating and note you add. Platter never shares,
scrobbles or sends it to your server or anyone else. It goes in the sync
file only if you turn on "Sync the diary to my devices" on each computer,
which is off to begin with. Export writes a text or CSV file only where you
choose to save it. Turn off "Keep a listening diary" and no new entries are
made.

## The sync file

Sync with a folder is off until you turn it on in Settings. When it's on,
Platter keeps one small file, `Platter/sync-<tag>.json`, in a folder you pick,
usually one your cloud app (OneDrive, iCloud Drive, Google Drive, Dropbox)
already keeps in step. Platter never uploads it anywhere itself; your cloud
app does that like any other file. The tag is a hash of your Plex account id,
not the id.

The file holds the settings that aren't marked This device only, your pins,
library folders and which playlists are in them, followed artists, hidden and
snoozed items, bookmarks, lyrics you wrote in the editor, transcribed lyrics
(unless you turn off "Sync transcriptions to my devices") and which songs'
lyrics you shared, your listening diary (only with "Sync the diary to my
devices" on), and for each of your
devices its name and when it last wrote the file. You choose which of these go
in under What to sync. It never holds your Plex token, API keys, the
ListenBrainz token, the Imgur client ID, AirPlay passwords or any other
secret: the app refuses to put anything shaped like one in, and a test checks
the written file.

To find a folder to suggest, Platter looks for the usual OneDrive, iCloud
Drive, Google Drive and Dropbox folders on this computer. It only looks; it
writes nothing until you pick one.

Copying keys between your computers (Settings, Sync) never uses the file.
The two computers talk directly on your local network, both signed in to the
same Plex account. The 6-digit code shown on one is typed on the other; it
turns into a one-time key, and the keys you tick are sent sealed with it and
go straight into the receiving computer's keychain. The code and the keys are
never logged.

## Keep my devices in sync

Devices you pair (Settings, Sync, Keep my devices in sync) swap the same
things the sync file holds, plus your saved looks, what each device has
downloaded (only shown on the others as a suggestion; nothing downloads by
itself) and plays you brought in from elsewhere. Your layout and Home's
shortcuts stay on each device. There's no server: at home the two talk
directly on your local network, every request signed with your Plex
account's key; away, through the same relay as listening sessions, sealed
end to end, so the relay sees random topic names and ciphertext. Only
devices signed in to the same Plex account (and Home user) pair or sync.

You pair once: the device you're adding shows a 6-digit code for a device
on the same network, and a long code with a QR code for one somewhere else.
Each turns into a key only the two devices know; the code itself is never
sent anywhere. A 6-digit code never goes near the relay. Your Plex token,
API keys and other secrets never travel this way either: the app refuses to
send or take anything shaped like one, and a test checks every message.
Turn Keep my devices in sync off and nothing is sent or taken; Unpair and
both devices forget the link.

## What stays on your machine

Your Plex token is kept in the OS keychain (Windows Credential Manager or
macOS Keychain). It's never written to a plain file or to the logs. API keys
and the ListenBrainz token you enter for artist info sources, AirPlay speaker passwords and the Imgur
client ID are kept the same way, as are a Jellyfin server's token and a
Navidrome or other Subsonic server's API key or password. Subsonic servers
check the sign-in on every request, so a password has to be kept; Platter
only ever sends the server a check made from it with a new random salt, never
the password itself. An API key is the safer choice where the server offers
one. On macOS they all share one keychain item
(named "vault" under app.platter.player) so the system asks for permission
at most once. The app data folder holds a small file, keychain-owner.json,
that lists which keychain items this build has saved again. It holds no
secrets.

The library cache, artwork cache, search history and listen log live in the
app's data folder, as do the cover links found for Discord and lyrics found on LRCLIB.

The now-playing feed for widgets is off until you turn it on in Settings. It
opens a port on 127.0.0.1 only (32540 unless you pick another), which only
programs on this computer can reach, never other devices on your network. It
serves the playing song's title, artists, album, cover, position and length,
and nothing else: no token, no server address, no library. It answers only
requests addressed to 127.0.0.1 or localhost and gives web pages no way to
read it from another site. A private session blanks it, and turning it off
closes the port.

If your Plex account is a Plex Home, each Home user you switch to in Platter
gets their own folder inside the data folder and their own keychain entries,
so their library, likes, history, queue, downloads and settings stay apart.
Switching asks plex.tv for that user's token. A user's PIN is typed by you,
sent once to plex.tv to switch and never saved.

Downloads are copies of songs from your own Plex server, kept in the app's
data folder (or a folder you pick) with their album covers. They never go
anywhere else, and Remove all downloads in Settings deletes them.

Go offline (in the app menu) stops network use: nothing goes to your
server, plex.tv, GitHub or the services above until you turn it off. The one
exception is a speech model download you start yourself in Settings.

## What is never collected

There's no analytics, telemetry or crash reporting that leaves your machine.
If crash reports get added later, they'll be saved locally and only sent if
you agree, and this file will say exactly what's in them.
