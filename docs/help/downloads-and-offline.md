# Downloads and offline

How to keep music on your computer, choose its quality and size, and what still works without your server.

## Downloading music

You can download albums, playlists, mixes and Liked Songs.

1. Open the album, playlist, mix or Liked Songs.
2. Press the download button next to the play button.
3. Platter fetches the songs in the background, one at a time. The button shows how far it has got.

Playing always comes first, so downloads never get in the way of what you're listening to. If you close Platter, downloads carry on where they stopped next time.

Downloaded items get a small mark. In Your Library, the Downloaded chip shows only what's on this computer.

Downloaded playlists and Liked Songs stay up to date. Songs you add are downloaded too, and a song you take out is removed from your computer once nothing else you downloaded needs it.

To keep Liked Songs on this computer all the time, turn on Settings, Downloads and devices, Download Liked Songs.

### Removing downloads

Press the download button again and confirm **Remove**. Platter tells you how much space that frees. To remove everything, use **Remove all downloads** in Settings, Downloads and devices.

## On the phone

On the phone, downloads live in Library like everything else you keep. Whatever you download shows there with the small mark: a hollow arrow while it waits, a small spinner while it comes, a filled arrow once it's on the phone. While songs come in, a strip over Library counts them.

Downloading a mix adds it to Library, with your playlists. Removing the download leaves it there. The add button on the mix's page takes it out of Library.

To see only what's on the phone, tap the round filter button at the start of Library's pills and pick Downloaded. Platter turns it on by itself when there's no connection. With it on, you can narrow it to playlists or albums.

Removing a download on the phone always asks first, whatever its size. Storage, Remove all downloads and Download over mobile data are in Settings, Downloads and devices. Go offline is also a tile at the top of Settings, and while it's on, Offline shows under the tabs.

Without a connection, songs that aren't on the phone are dimmed and a tap does nothing. Home shows what's on the phone, and Search lists only the songs that can play.

## Download quality

Settings, Downloads and devices, Download quality decides what gets saved:

- Original keeps each file as it is, at full quality. This is the usual setting.
- 320, 192 or 128 kbps MP3 are smaller files your server makes, which take less space.

A change applies to new downloads. Songs you already downloaded stay as they are.

Some Jellyfin and Subsonic accounts aren't allowed to download. Settings, Accounts and services, Servers and libraries says so under the server, and the server's owner can allow it.

## Storage and the limit

Settings, Downloads and devices shows how much space your downloads use.

- Download storage limit stops downloads at the size you pick, from 5 GB to 500 GB (20 GB to begin with). A banner tells you when downloads have stopped. Remove some or raise the limit to carry on.
- Download location is the folder downloads are kept in. Changing it moves them there.
- Artwork and cache size limits the space cover art takes. Clearing it frees the space, and art downloads again as you browse.

Downloads also stop if your computer runs out of space.

## Downloading at home only

Settings, Downloads and devices, Download only on your home network is on to begin with. Downloads wait while you reach your server from away from home or through the Plex relay, and carry on when you're home. Turn it off to download anywhere. See [Connecting to your server](connecting.md#home-and-away-from-home).

## Go offline

Go offline stops Platter using the network. Turn it on in Settings, Downloads and devices, Go offline, or from the tray menu while Platter sits in the tray.

While it's on, nothing goes to your server, plex.tv, artist info sources, lyrics lookups, Discord, share links or update checks. Only music on this computer plays. The one exception is a speech model download you start yourself in Settings. Turn Go offline off to use your server again.

## What works offline

The same happens when your server is down, your internet drops, or you turn on Go offline. An icon in the top bar tells you why.

- Downloaded songs play as usual.
- Songs Platter saved ahead of time for the queue play too (see Settings, Playback and sound, Songs to load ahead).
- Songs that aren't on this computer are dimmed. If you play a list that has some, Platter skips them and tells you once.
- Home shows an On this computer shelf with what you can play.
- You can browse your library and search it, since Platter keeps a copy on your computer.

![Songs that aren't on this computer are dimmed while the server is offline](images/offline-dimmed.png)

Some things need the server or the internet and wait until they're back, such as the About the artist section and credits in the now playing panel.

When your server is reachable again, everything comes back by itself and Platter says "Your server is back."

<!-- TODO: confirm whether lyrics for downloaded songs show while offline. -->

If downloads seem stuck, see [Troubleshooting](troubleshooting.md).
