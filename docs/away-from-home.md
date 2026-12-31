# Listening away from home

The server's page asks how you want to do this, and nothing happens before you answer. The app asks once as well.
You can change both later. No choice opens a port on your router.

| | Straight to your computer | Tailscale | Not at all |
| --- | --- | --- | --- |
| To install or sign up for | Nothing | The Tailscale app on every device, and an account | Nothing |
| Who can see your internet address | Computers on BitTorrent's network | Tailscale | Nobody new |
| Works from | Most networks, see the limits below | Anywhere Tailscale works | Your home network. Downloads play anywhere |

## Straight to your computer

The server and the app find each other through the public network that BitTorrent uses to find peers ("mainline DHT").
Each leaves a short encrypted note there with its address. Then both send to each other at the same moment, so that
both routers let the answers in, and a QUIC connection runs directly between them. No Sonora server or relay sits in the middle.

An app that was connected before dials the last known address at once, and leaves its note directly with the computers that
the server asks. It searches the network for a new address only when that does not work within three seconds. The server
keeps its port and those computers when it starts again, so that the last known address usually stays right.

**What others can see.** Computers on that network can see your internet address, and your provider can see that you use
it. It may look like torrent activity. They cannot read the notes, your music or your sign-in: all of that is encrypted, and
the app checks the server's key.

**How the server stays quiet.** Every computer it talks to there sees your address, so it talks to few:

- It announces its address only for devices that do not know it: new devices, invitations and recovery codes, and
  everyone after the server restarted or its internet address changed. Each device then remembers the address and says
  so, at home or elsewhere, and the announcement for that device stops.
- With nothing to announce, it only asks the same 16 computers every two seconds whether an app wants to connect. This
  cannot stop: without an open port, the server has to send something to an app first. When some of them disappear, it asks
  the others for replacements. It searches the whole network only at its first start, after an outage, and every six hours.
- An open recovery code keeps its announcement going. So does a device with an app from before this change, or one that
  was not used for a week, in case it lost what it remembered.

**Who gets in.** From outside, a password is not enough. Only signed-in devices, one-time invitations and recovery codes
get in. Signing a device out also ends its connection.

**What has been tried.** Two homes, over the real network, with FLAC files playing at once. Normal routers and a phone
network were also tried with simulated networks. One phone was tried on mobile data.

**Limits.**
- It fails when the router at home uses a new outside port for every destination. The app then says so.
- The first connection can take up to a minute.
- IPv6 has not been tried.

## Tailscale

Your own private network, with an account at Tailscale. Apps learn the server's address there, and use it when the home
address does not answer. Tailscale may ask your router for a port by itself, unless you turn that off there.

## Recovery codes

A recovery code signs you in when no other signed-in device is near. Make one beforehand in the app: Settings, then the
menu of the server. It works once. Keep it like a password.

## Security

- The server makes its own key, `server.key` in its data folder. Apps remember it and refuse any other server.
- When you sign in with a password, the app shows a security code. Go on only if the server shows the same one. A QR code
  already holds the key, so there is nothing to compare.
- Browsers on other computers warn about the server's certificate, because no public authority knows your server.
- Without encryption, the port only serves the computer itself, a redirect to the encrypted page, and signed song links
  for speakers.

The code has been reviewed during development, but no independent security audit has been done.
