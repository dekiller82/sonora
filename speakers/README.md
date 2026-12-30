# Speakers

Plays on Google Cast, Sonos, DLNA and AirPlay speakers. The crate documentation in `src/lib.rs`
explains the interface, and `examples/speaker.rs` uses all of it:

```sh
cargo run -p sonora-speakers --example speaker                          # what is in the home?
cargo run -p sonora-speakers --example speaker -- "Living room" a.flac b.flac
```

| System | Sent as | Lossless up to | Next song |
| --- | --- | --- | --- |
| Google Cast | the original file, or FLAC | 96 kHz, 24 bits | from the device's queue, with a short pause |
| Sonos | the original file, or FLAC | 48 kHz, 24 bits (16 on S1) | gapless |
| DLNA | the original file, FLAC or WAV, by what the device lists | depends on the device | gapless if the device takes the next song early |
| AirPlay 1 and 2 | one Apple Lossless stream | 44.1 kHz, 16 bits | gapless |

`Speaker::delivery` tells what happens to a given file before it plays. AirPlay has two seconds between
a command and the sound.

## What has been tested

No real speaker yet.

| | Tests in this folder | Independent programs, tried by hand |
| --- | --- | --- |
| Google Cast | pretend device | message format only, read by pychromecast |
| Sonos | pretend device | commands only, see below |
| DLNA | pretend device | gmediarender 0.1 |
| AirPlay 1 | pretend speaker | shairport-sync 3.3.8, shairplay 0.13 |
| AirPlay 2 | key exchange only | shairplay 0.13 |

With gmediarender, shairport-sync and shairplay, two songs in a row arrived with every sample intact and no gap.

No independent Sonos or Cast receiver that plays was found, so these two were compared on paper as well:

- **Cast:** queue messages against Google's receiver reference and castv2-client. Google does not say
  whether each song in a queue gets its own media session, so both ways are handled and tested.
- **Sonos:** the whole command sequence against @svrooij/sonos, both sent to a recorder that answers with
  the published description of a real Sonos Port (from wez-sonos). Apart from the song description, they
  are the same. The formats follow Sonos's own list.

Sonos can switch off this kind of control: in its app under Account, Privacy & Security, Connection
Security, "UPnP" must be on, which it is unless someone changed it.

## What the app must allow

- **Windows:** speakers connect to a port of this program, so the firewall must let it in.
- **macOS:** `NSLocalNetworkUsageDescription`, and `NSBonjourServices` with `_googlecast._tcp`,
  `_raop._tcp`, `_airplay._tcp` and `_sonos._tcp`. In the sandbox also the network server entitlement.
- **Android:** `CHANGE_WIFI_MULTICAST_STATE` and a held `MulticastLock` while searching. While music
  plays, a foreground service and a Wi-Fi lock, because the speaker reads the file from the phone.

## Not supported

Apple TVs that ask for a code, Macs as AirPlay speakers, and several AirPlay speakers in step.
