# OR Network

An [OpenRecord](https://openrecord.studio) plugin that carries the program of one
computer to another on the local network, picture and sound, for a setup with two
PCs.

![The computer that sends, and the one that receives](listing/banner.png)

- What your encoder made is sent as it is: H.264, HEVC or AV1, with the sound. There
  is no second encoding.
- On the other computer it is a source of a scene and a sound of the mixer, kept
  together.
- The computers find each other, pair once with a code of 8 figures, and connect
  again by themselves.
- Everything is encrypted, and nothing goes to a public address.

**It is not NDI.** The transport is this project's own, named OpenRecord Link. It does
not speak to NDI devices or programs, and nothing of the NDI SDK is in it.

| | Sends | Receives |
|---|---|---|
| Windows | yes | yes |
| Linux, macOS | yes | no: there is no decoder there that the plugin may use yet, and its source says so |

## Install

Needs an OpenRecord version after 1.0.0-beta.1 (host API 0.1.4), on both computers.

```sh
or plugin add https://github.com/BuuDevOff/openrecord-network
```

Then follow the [user guide](docs/guide.en.md) ([en français](docs/guide.fr.md)).

## What it asks for

| Permission | Why |
|---|---|
| `stream-output` | to be given the encoded program, on the computer that sends |
| `video-source`, `audio-source` | to show and play it, on the one that receives |
| `notify` | to tell you the code |
| `hotkeys` | for its two actions, **New code** and **Forget the paired computers** |
| `storage` | its key, the computers it knows, and how it sends |

It listens on UDP port 47810 only while it sends or while a source shows how it
sends. It looks for other computers only while a source or the mixer uses one.

## How it works

- **Transport.** QUIC ([quinn](https://github.com/quinn-rs/quinn)), with TLS 1.3 by
  [rustls](https://github.com/rustls/rustls) and *ring*. Each packet has a stream of
  its own, so a late picture does not hold back the sound. QUIC sends again what is
  lost.
- **Pairing.** Each computer makes a certificate. The code goes through SPAKE2, a
  password-authenticated key exchange, tied to the two certificates and to the TLS
  session: someone who listens learns nothing, and someone in the middle has one guess
  in a hundred million for each try. The code changes after 5. From then on each
  computer knows the other's certificate.
- **Discovery.** DNS-SD over multicast DNS, service `_openrecordlink._udp`. It says the
  name you gave the computer.
- **Delay.** Packets wait for the time you set. The clock of the other computer is
  followed little by little: the sound is read up to 0.3 % faster or slower.
- **When the network does not follow.** A picture that is late is waited for, since the
  next ones need it. After half a second the sender leaves out what waits, up to the
  next keyframe.
- **Joining.** The sender keeps the pictures since the last keyframe and gives them to
  who joins, so the picture comes at once.

## Measured

Both ends on one computer, over loopback, through a network made by the tests: a real
program of 1280 x 720 at 60 pictures a second, H.264 at 6 Mb/s and AAC, a buffer of
100 ms and the sound in use. Run `cargo test -- --nocapture` for yours.

| Network | Result |
|---|---|
| nothing lost | 188 ms to the picture |
| 2 % lost, 2 to 5 ms more each way | 188 ms to the picture, the sound within 8 ms of it |
| cut for 2 seconds | pictures again 0.2 to 0.4 s after it came back |

"To the picture" is from the moment OpenRecord hands a packet to the plugin that sends
to the moment the other plugin hands the picture to OpenRecord. The encoder before it
and the display after it are not in it. Of these times, 180 ms are waited on purpose:
the buffer, and the 80 ms of the sound.

The transport alone, with [`examples/link.rs`](examples/link.rs) between two Linux
containers on a virtual network and 20 Mb/s of made-up pictures: 0.6 ms on the way for
the middle one.

## Limits

- **The program only.** `stream-output` gives the plugin the picture and the mix of a
  stream. A single source or a single track cannot be sent.
- **No keyframe on request.** A plugin cannot ask the encoder for one. After pictures
  are left out, the picture stays still until the next keyframe that comes by itself.
- **One sound.** OpenRecord hears one sound for the whole plugin. With several sources,
  it is the first one whose setting **Its sound is the plugin's** is on.
- **80 ms for the sound.** OpenRecord asks a plugin for its sound 80 ms ahead. While the
  sound is used, the picture waits as long.
- **Decoding is done by the processor**, with the decoders of Windows, and each picture
  crosses a pipe uncompressed: at 1920 x 1080 and 60 pictures a second that is 500 MB a
  second. HEVC and AV1 need the video extensions of the Microsoft Store. 8 bits only,
  no HDR.
- **IPv4 only**, on private and link-local addresses. A VPN with addresses in
  `100.64.0.0/10` is refused, as public addresses are.
- **The key is in a file** of the plugin's data folder, readable by your account and
  not encrypted, as the settings are.
- **The `spake2` crate says that it had no independent audit.**
- The cards and notifications are in the language of the system, English or French:
  OpenRecord does not tell a plugin which one it shows.

Not tried yet:

- two real computers, a cable, Wi-Fi, and a firewall that is on. Discovery and pairing
  were tried between two containers;
- a real stream in HEVC, in AV1, with B-frames, or larger than 1280 x 720;
- macOS: the plugin was neither built nor run there. On Linux the transport was run, and
  the whole plugin only built;
- the source, its settings and the shortcuts in the window of OpenRecord. The plugin was
  run in OpenRecord's plugin host, without its window.

## For developers

| File | What it does |
|---|---|
| [`src/app.rs`](src/app.rs) | the conversation with OpenRecord |
| [`src/transport.rs`](src/transport.rs) | the boundary between it and what carries the program |
| [`src/link/`](src/link) | OpenRecord Link: identity, pairing, discovery, sender, receiver |
| [`src/play/`](src/play) | order, clock, sound, and the thread that decodes |
| [`src/decode/`](src/decode) | Media Foundation on Windows |
| [`tests/link.rs`](tests/link.rs) | two ends through a network that loses, delays and stops |
| [`tests/two_computers.rs`](tests/two_computers.rs) | two whole plugins, a real H.264 and AAC program between them |
| [`examples/link.rs`](examples/link.rs) | the transport alone, to try between two computers |

Another transport, NDI for one, would be a module beside `link` that implements the
traits of `src/transport.rs`. There is none, and no setting for it.

Building on Windows needs CMake, for libopus.

## Licence

[MIT](LICENSE). libopus, which decodes the sound of a computer that streams in Opus, is
under the BSD licence.
