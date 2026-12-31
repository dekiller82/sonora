# Sonora

A music server you run yourself, with one app for Windows, Linux, macOS and Android.
Your original files play losslessly and without gaps, with a waveform seek bar. The app
signs in to several servers and shows them as one library.

## Install

Take the files from the [latest release](https://github.com/dekiller82/sonora/releases/latest).

**Server on Windows**

1. Unpack `sonora-server-windows-x64.zip` into a folder of its own, such as `C:\Sonora`, and start `sonora-server.exe`.
   The program is not registered with Microsoft, so Windows may warn: choose **More info**, **Run anyway**.
2. When the firewall asks, allow **private networks**. Phones cannot reach the server otherwise.
3. The setup page opens in your browser. Make the administrator account and add your music folder.
4. The server runs as long as its window is open. To start it with Windows, press Win+R, type `shell:startup`
   and put a shortcut to `sonora-server.exe` in that folder.

**App on Android**

1. Open `sonora-android-arm64-v8a.apk` on the phone. Phones from before about 2017 need the `armeabi-v7a` one.
   Android asks once whether your browser may install apps.
2. On the server's page, choose **Show QR code**, and scan it in the app. Or pick your server from the list and
   sign in with your password, after checking that the app and the server show the same security code.

**App on Windows**: unpack `sonora-windows-x64.zip` and start `sonora.exe`.

## Build and run the server

```sh
cargo run --release -p sonora-server
```

Open http://localhost:4747 to make the administrator account, add music folders and invite
users. Everything is set on that page. `--data` chooses where the server keeps its database
and `--listen` its address and port. Apps find the server at home over UDP port 4747, so a
container needs that port as well.

Apps and browsers on other devices use the server encrypted. The server makes its own key, `server.key` in its data
folder: apps remember it and refuse any other, and a browser warns about it, because no public authority knows your
server. Without encryption the port only serves the computer itself and signed song links for speakers.

Podcasts need no folder. People find and follow them in the app, and the server fetches the episodes.

## Listening away from home

The server's page asks how you want to do this, and nothing happens before you answer. No choice opens a port on your
router.

- **Straight to your computer.** The server and the app find each other through the public network of BitTorrent
  ("mainline DHT") and then connect directly. The network only carries encrypted notes with their addresses. Its
  computers can see your internet address, and your provider can see that you use it. Music and sign-in run end to end
  encrypted over QUIC, and the app checks the server's key. From outside, a password is not enough: only signed-in
  devices, one-time invitations and recovery codes get in. This does not work between every pair of networks. It
  fails when the router at home uses a new outside port for every destination.
- **Tailscale.** Your own private network, with an account at Tailscale. The apps use the server's address in it.
- **Not at all.** Only your home network.

For a time without another signed-in device, make a **recovery code** in the app: Settings, the menu of the server.
Keep it like a password.

## Build and run the app

Needs Rust, Flutter 3.50.4 and, on Linux, `libgtk-3-dev libasound2-dev clang cmake ninja-build`.

```sh
cd client && flutter run --release
```

## Layout

| Folder | What it holds |
| --- | --- |
| `media` | Decoding, shared by the server and the app |
| `update` | Finding, checking and swapping in new versions, for the server and the app |
| `server` | Scanning, accounts, streaming, statistics and the administration page |
| `trust` | The server's key, and how the app checks it |
| `away` | The direct connection from elsewhere. `tools/try/nat.sh` tries it between two pretend networks |
| `core` | The app without screens: player, merged library, downloads, connections |
| `speakers` | Playback on Cast, Sonos, DLNA and AirPlay speakers |
| `client` | Flutter screens, and `client/rust`, the bridge to `core` |

After changing `client/rust/src/api`, run `flutter_rust_bridge_codegen generate` (2.13.0) in `client`.

## Releases

Raise the version in `Cargo.toml` and `client/pubspec.yaml` (a test says what the second one
needs), then start the **Release** workflow. It builds, signs and publishes every download, and
installed servers and apps offer the new version. Server administrators update on the server's page
or in the app under Settings, Updates. A server that cannot start as the new version goes back to the last one.

Anyone with write access can start it from the main branch. Nobody needs the keys on their own computer.
The workflow reads them from the secret `SIGNING_KEYS` of the GitHub environment `release`. It is a
base64 tar.gz with `update.pem` (Ed25519), `android.p12` and `android.pass`. Without them, installed
apps refuse later updates, so keep a copy.

## Checks

```sh
cargo build -p sonora-server && cargo test --workspace --exclude sonora_bridge
cd client && flutter analyze
```

`cargo run -p sonora-core --example clock` shows whether the sound device keeps time.

The **Build** workflow makes the apps and servers for every system. Start it from the Actions
tab, for one platform or all. **Try** then runs
the result on Windows and in an Android emulator, and prints pictures in its log.
