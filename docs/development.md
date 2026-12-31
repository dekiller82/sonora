# Building and working on Sonora

## Layout

| Folder | What it holds |
| --- | --- |
| `media` | Decoding, shared by the server and the app |
| `update` | Finding, checking and swapping in new versions, for the server and the app |
| `server` | Scanning, accounts, streaming, statistics and the administration page |
| `tray` | `sonora-tray`: the same server behind an icon next to the clock, on Windows and Linux |
| `trust` | The server's key, and how the app checks it |
| `away` | The direct connection from elsewhere. `tools/try/nat.sh` tries it between two pretend networks |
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
tab, for one platform or all. **Try** then runs
the result on Windows and in an Android emulator, and prints pictures in its log.

## Releases

Raise the version in `Cargo.toml` and `client/pubspec.yaml` (a test says what the second one
needs), write the release page in `docs/releases/VERSION.md`, then start the **Release** workflow. Its `notes` are a
short plain text for the update dialog. It builds, signs and publishes every download, and
installed servers and apps offer the new version. Server administrators update on the server's page
or in the app under Settings, Updates. A server that cannot start as the new version goes back to the last one.

Anyone with write access can start it from the main branch. Nobody needs the keys on their own computer.
The workflow reads them from the secret `SIGNING_KEYS` of the GitHub environment `release`. It is a
base64 tar.gz with `update.pem` (Ed25519), `android.p12` and `android.pass`. Without them, installed
apps refuse later updates, so keep a copy.
