> [!CAUTION]
> **Not ready for deployment.** Sonora is in active development. That applies to release 0.1.0 and to the code in this
> repository. Expect bugs and breaking changes, and use it for testing only. It has had no independent security audit, and
> [several parts are untested](#what-has-been-tried).

<div align="center">

<img src="docs/images/logo.svg" width="96" alt="">

# Sonora

**Your own music, podcasts and audiobooks, from your own server, on all your devices.**

Lossless, gapless, and with the shape of every song in the seek bar.

[![Latest release](https://img.shields.io/github/v/release/dekiller82/sonora?color=ff8a4c&label=release)](https://github.com/dekiller82/sonora/releases/latest)
![Windows, Linux, macOS, Android](https://img.shields.io/badge/apps-Windows%20%7C%20Linux%20%7C%20macOS%20%7C%20Android-444)
![x86-64 and ARM](https://img.shields.io/badge/runs%20on-x86--64%20%7C%20ARM-444)

[Features](#features) · [Install](#install) · [Away from home](#away-from-home) · [What has been tried](#what-has-been-tried) · [Build it](#build-it-yourself)

<img src="docs/images/home.webp" alt="The Sonora app on a computer: the library at the left, albums and mixes in the middle, the playing song at the right, and a waveform as seek bar">

</div>

<br>

> [!IMPORTANT]
> **This page describes the code in this repository, which is ahead of the latest release, 0.1.0.** Features marked 🆕
> come with the next release. To use them now, [build Sonora yourself](#build-it-yourself).
>
> In 0.1.0, leave **Allow remote access** off: it uses public relay servers and asks your router to open a port, and
> sign-ins cross your home network unencrypted. The code here no longer does any of that.

## Features

<table>
<tr>
<td width="50%" valign="top">

### 🎧 Sound
- Plays your original files, at their own sample rate where the sound device can
- No gaps between songs. Crossfade if you want it, never inside an album
- FLAC, Apple Lossless, WAV, AIFF, MP3, AAC, Opus and Vorbis
- Six-band equaliser, and the same volume for every song
- 🆕 Smaller Opus streams for mobile data, if you choose them
- 🆕 Played songs stay on the phone up to a size you choose, so playing them again uses no data

</td>
<td width="50%" valign="top">

### 📚 Library
- Several servers at once, shown as one library, with filters
- 🆕 Playlists with songs from different servers
- 🆕 Tracklists for long mixes, from a `.cue` file next to the music or a cue sheet inside a FLAC
- Playlists to share with others, or to make together
- Search, genres, liked songs, sorting
- Finds missing covers, artist pictures, years and lyrics. 🆕 It asks you first

</td>
</tr>
<tr>
<td valign="top">

### ✨ Listening
- Waveform seek bar for every song
- Lyrics that move along with the song
- Daily mixes, song radio and autoplay, worked out on your device
- 🆕 Sort, filter and mix by BPM and key, from the tags of your DJ program
- Listening stats and history
- Sleep timer and queue
- Control your other devices, pick songs that play there, and move the music between them

</td>
<td valign="top">

### 🏠 Your server
- Everything is set on one web page
- Accounts for family and friends, each with their own libraries
- New and changed files are picked up by themselves
- 🆕 Apps find it at home, and sign in with a QR code
- 🆕 Every connection from an app is encrypted

</td>
</tr>
</table>

### How it looks

<table>
<tr>
<td width="50%"><img src="docs/images/album.webp" alt="An album page with its songs, in the colour of the cover"><br><b>Albums</b> take the colour of their cover</td>
<td width="50%"><img src="docs/images/lyrics.webp" alt="Lyrics on the whole page, with the current line highlighted"><br><b>Lyrics</b> move along with the song</td>
</tr>
<tr>
<td><img src="docs/images/podcast.webp" alt="A podcast page with its episodes"><br><b>Podcasts</b> next to your music</td>
<td><img src="docs/images/stats.webp" alt="Listening stats: time listened, plays, time of day and top songs"><br><b>Stats</b> that stay on your own server</td>
</tr>
</table>

### In your pocket

Download albums, playlists and episodes, and they play without a connection. 🆕 A downloaded playlist follows its
changes. 🆕 Their covers, waveforms and lyrics come
along. 🆕 Downloads go on where they stopped after a restart, and wait for Wi-Fi unless you allow mobile data. 🆕 Save songs, albums and
playlists as normal files, byte for byte the originals, when the administrator allows it. Android has controls on the lock screen, and Android Auto (not tried in a car yet).

<div align="center">
<img src="docs/images/phone.webp" alt="Sonora in its phone layout: home, player, lyrics and an album">
</div>

### Podcasts and audiobooks

Search for a podcast or paste its feed address. New episodes can download by themselves, and disappear once played.
Podcasts and audiobooks remember where you stopped, on every device. They have chapters, a sleep timer, and a speed setting
that keeps the pitch.

### One page for the whole server

<div align="center">
<img src="docs/images/server.webp" width="720" alt="The server's page with its address and libraries">
</div>

### Speakers in your home

Google Cast, Sonos, DLNA and AirPlay, straight from the app. How much of the original quality arrives depends on the
system: [the details](speakers/README.md). These have not been tried with real speakers yet.

## Install

For testing only: Sonora is [not ready for deployment](#what-has-been-tried).

Take the files from the [latest release](https://github.com/dekiller82/sonora/releases/latest). It has servers and apps for
Windows, Linux and macOS, on x86-64 and ARM, and the Android app.

**Server on Windows**

1. Unpack `sonora-server-windows-x64.zip` into a folder of its own, such as `C:\Sonora`, and start 🆕 `sonora-tray.exe`.
   The program is not registered with Microsoft, so Windows may warn: choose **More info**, **Run anyway**.
2. When the firewall asks, allow **private networks**. Phones cannot reach the server otherwise.
3. The setup page opens in your browser. Make the administrator account and add your music folder.
4. The server runs behind its icon next to the clock. Windows may keep the icon under the **^** arrow. Click it for the
   settings, or right-click it for the status, **Start with Windows**, the data folder, the log and **Quit**.

`sonora-server.exe` is the same server in a terminal window, without an icon. It is the only one in 0.1.0.

**Server on Linux**: unpack `sonora-server-linux-x64.tar.gz`. 🆕 `sonora-tray` has the same icon and menu on a desktop.
Plain GNOME shows such icons only with the AppIndicator extension. `sonora-server` needs no desktop.

**App on Android**

1. Open `sonora-android-arm64-v8a.apk` on the phone. Phones from before about 2017 need the `armeabi-v7a` one.
   Android asks once whether your browser may install apps.
2. Sign in:
   - **0.1.0:** type the address that the server's page shows, and your user name and password.
   - 🆕 **Newer builds:** choose **Show QR code** on the server's page, and scan it in the app. Or pick your server from the
     list and sign in with your password, after checking that the app and the server show the same security code.

**App on Windows**: unpack `sonora-windows-x64.zip` and start `sonora.exe`.

Going from 0.1.0 to a newer build, update the server and the apps together. Everyone then signs in once more.

## Away from home

🆕 The server's page asks how you want to listen elsewhere, and nothing happens before you answer. No choice opens a port on
your router.

- **Straight to your computer.** The app and the server connect directly, encrypted from end to end, with no company in
  between. To find each other they use BitTorrent's public address network. **Computers on that network can see your internet
  address**, but not your music or your sign-in. It works between most networks, not all.
- **Tailscale.** Your own private network, with an account at Tailscale.
- **Not at all.** Only your home network. Downloads still play anywhere.

[How it works, what others can see, and its limits](docs/away-from-home.md)

## What has been tried

Sonora is in active development and not ready for deployment. Current state:

| | |
| --- | --- |
| ✅ **Used for real** | Server and app on Windows. The direct connection between two homes, with FLAC |
| 🧪 **Tried in tests or simulators** | Server and app on Linux. Android in an emulator. Cast, Sonos, DLNA and AirPlay against stand-ins for speakers |
| ❔ **Not tried yet** | Real speakers, Android Auto, the macOS app, the direct connection on a phone network, updating on Android and macOS |

If you try one of these, [tell us how it went](https://github.com/dekiller82/sonora/issues).

## Build it yourself

**The server** needs [Rust](https://rustup.rs):

```sh
cargo run --release -p sonora-server
```

Open http://localhost:4747 to set it up. `--data` chooses where the server keeps its database, and `--listen` its address
and port. `cargo run --release -p sonora-tray` starts the one with the icon (Windows and Linux). Apps find the server at home over UDP port 4747, so a container needs that port as well.

**The app** needs Rust, [Flutter 3.50.4](https://docs.flutter.dev/get-started) and, on Linux,
`libgtk-3-dev libasound2-dev clang cmake ninja-build`:

```sh
cd client && flutter run --release
```

[How the code is laid out, checks and releases](docs/development.md)

*The music, artists, podcasts, books and covers in the pictures are made up.*
