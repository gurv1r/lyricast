<p align="center"><img src="assets/banner.svg" alt="lyricast: the line you hear, on your Discord profile, in time" width="100%"></p>

lyricast puts the lyric you are hearing on your Discord profile, next to the
song, the cover and a progress bar. It is a small background program for Linux.

- **Stays in time.** Discord takes only 5 updates every 20 seconds. Lines that go
  by faster are grouped into short cards, so the lyrics don't fall behind.
- **Follows you.** Seek, pause or skip, and the card follows.
- **Fits.** Lyrics are wrapped into two short rows that profile cards don't cut off.
- **No logins.** It never asks for a Discord or Spotify password or token.
- **Light.** About 8 MB of memory. It wakes when the player or the lyrics change.

## Install

You need Linux with systemd, a Discord client and a music player.

1. Create a free application at <https://discord.com/developers/applications>
   and copy its **Application ID**. It isn't a secret, and you don't need a bot.
2. Download the file for your computer from
   [Releases](https://github.com/gurv1r/lyricast/releases/latest) (`x86_64` for
   most PCs), then unpack and install it:

   ```sh
   tar xf lyricast-*.tar.gz
   cd lyricast-*/
   ./install.sh
   ```

3. Put the ID in `~/.config/lyricast/config.toml`, then start it:

   ```sh
   systemctl --user restart lyricast
   ```

**On Arch**, you can replace step 2 with a package that pacman manages:

```sh
git clone https://github.com/gurv1r/lyricast
cd lyricast/packaging/aur
makepkg -si
```

Then do step 3, with `systemctl --user enable --now lyricast` to start it.

To build it yourself instead, install [Rust](https://rustup.rs), clone this
repository and run `./install.sh` there.

It starts at every login from then on. Your Discord client must be allowed to
share your activity.

## Use

| | |
|---|---|
| `lyricast now` | show the song, where its lyrics come from, and its cards |
| `systemctl --user stop lyricast` | off until next login |
| `systemctl --user disable --now lyricast` | off for good |
| `journalctl --user -u lyricast` | see what it is doing |

[`config.example.toml`](config.example.toml) lists every setting, such as
`offset_ms` if the lyrics seem early or late.

**Two cards on your profile?** The other one is Discord's own. Turn off "Display
Spotify as your status" in Discord's connection settings.

## What it works with

| | Tested | Should work |
|---|---|---|
| **Players** | [Spotifast](https://github.com/crmne/spotifast), Spotify for Linux (Flatpak) | anything that `playerctl -l` lists: add its name to `players` |
| **Discord** | [Yapfast](https://github.com/yapfast/yapfast), Vesktop | the official app, and others with a local Rich Presence socket |

If you try another, please say how it went in an
[issue](https://github.com/gurv1r/lyricast/issues).

## Where the lyrics come from

1. **Spotify's own**, if Spotifast has saved them. It does so while its lyrics
   panel is open, and keeps them for later plays.
2. **[LRCLIB](https://lrclib.net)** otherwise. Its lyrics are written by volunteers
   and are sometimes wrong or missing. You can add or correct them there.

Without synced lyrics, the card shows the song, artists and album. Very fast songs
lose some lines, because Discord doesn't allow enough updates to show them all.

## Privacy

Song title, artist, album and length go to lrclib.net to find lyrics. Results are
kept in `~/.cache/lyricast`. The card is visible to whoever can see your Discord
activity, and lyrics are shown as written, explicit ones included.

## Thanks

The idea comes from
[discordrpc-spotifylyrics](https://github.com/earmarks/discordrpc-spotifylyrics)
and [mpris-lyrics-rpc-bridge](https://github.com/xlfries/mpris-lyrics-rpc-bridge).
lyricast is written from scratch and contains no code from either.

[MIT licence](LICENSE). Not affiliated with Discord or Spotify.
