# Sonora

A music server you run yourself, with one app for Windows, Linux, macOS and Android.
Your original files play losslessly and without gaps, with a waveform seek bar. The app
signs in to several servers and shows them as one library.

## Run the server

```sh
cargo run --release -p sonora-server
```

Open http://localhost:4747 to make the administrator account, add music folders and invite
users. Everything is set on that page. `--data` chooses where the server keeps its database
and `--listen` its address and port.

Podcasts need no folder. People find and follow them in the app, and the server fetches the episodes.

Away from home, turn on **Remote access** on the same page and type the server code into the
app. It needs no port forwarding. With Tailscale, use the Tailscale address on that page.

## Run the app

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
tab, for one platform or all, or push a tag that starts with `v`.
