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
| `server` | Scanning, accounts, streaming, statistics and the administration page |
| `core` | The app without screens: player, merged library, downloads, connections |
| `speakers` | Playback on Cast, Sonos, DLNA and AirPlay speakers |
| `client` | Flutter screens, and `client/rust`, the bridge to `core` |

After changing `client/rust/src/api`, run `flutter_rust_bridge_codegen generate` (2.13.0) in `client`.

## Checks

```sh
cargo build -p sonora-server && cargo test --workspace --exclude sonora_bridge
cd client && flutter analyze
```

`cargo run -p sonora-core --example clock` shows whether the sound device keeps time.

The **Build** workflow makes the apps and servers for every system. Start it from the Actions
tab, for one platform or all, or push a tag that starts with `v`.
