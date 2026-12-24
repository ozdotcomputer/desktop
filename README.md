# desktop

A desktop app for macOS and Linux that records your calls for Oz. Turn
recording on during a call and it sends your microphone and the call audio to
the Oz runtime you paired it with. Oz turns the session into a transcript and
a meeting note.

It is also a template: a from-scratch Rust app, built with GPUI, that talks to
Oz only through public surfaces. Sign-in happens in your browser. The app gets
a device token, then uses the `/v1` device wire through
[sdk-rust](https://github.com/ozdotcomputer/sdk-rust).

This version signs in, pairs the computer, sends heartbeats, sits in the tray
and records: the microphone and the computer's own audio, as two streams, to
disk, and sends them to Oz. Meeting notes come in a later version.

## What we collect

- What this app sends: audio only while you have recording on, your notes for
  that session, and device heartbeats, all to the runtime you paired with.
  Heartbeats from this version carry no fields. To pair, it also sends sign-in
  requests, this computer's name and its host name to the Oz server you enter.
  Requests the app makes itself (sign-in, pairing, audio uploads) carry the
  `User-Agent` `desktop/<version>`; requests through sdk-rust (heartbeats)
  carry `sdk-rust/<version>`. No
  device, OS or host details go in that header.
- What it never sends: no telemetry, no analytics, nothing to third parties,
  nothing to Oz except the sign-in and pairing above and the runtime you
  paired with.
- On your machine: the device token is in the OS keychain. The runtime
  address, runtime id, device id and computer name are in `config.json` in the
  platform config dir. Recorded audio, once recording exists, stays on disk
  until the runtime confirms it has it, then for 48 hours. Audio the runtime
  has not confirmed is never removed. It is in the `sessions` folder of the
  platform data dir (`~/.local/share/oz-desktop` on Linux,
  `~/Library/Application Support/computer.oz.oz-desktop` on macOS), one Ogg
  Opus file per stream and minute.

Full text: <https://oz.computer/what-we-collect>.

## Build and run

You need Rust 1.100 or newer. With rustup, `rust-toolchain.toml` picks the
version for you.

### Linux

Install the packages GPUI needs for Wayland, X11, fonts and Vulkan, and a
graphics driver with Vulkan support.

Debian and Ubuntu:

```sh
sudo apt install build-essential pkg-config libfontconfig-dev libwayland-dev \
  libxkbcommon-dev libxcb1-dev libxkbcommon-x11-dev libvulkan1
```

Fedora:

```sh
sudo dnf install gcc pkgconf-pkg-config fontconfig-devel wayland-devel \
  libxkbcommon-devel libxcb-devel libxkbcommon-x11-devel vulkan-loader
```

Arch:

```sh
sudo pacman -S --needed gcc pkgconf fontconfig wayland libxkbcommon libxcb \
  libxkbcommon-x11 vulkan-icd-loader
```

At run time the app needs a Secret Service provider for the keychain (GNOME
Keyring or KWallet). For the tray it needs a StatusNotifierItem host (KDE
Plasma, or GNOME with the AppIndicator extension). Without a tray the app
uses its window only, and closing the window quits.

### macOS

Install Xcode, which GPUI uses to compile its Metal shaders, and select it:

```sh
sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer
```

The app lives in the menu bar.

### Run

```sh
cargo run -p desktop
```

The server step is prefilled with the official Oz gateway,
`https://gateway.ozishome.com`. To use your own gateway, type it on that step
or prefill it:

```sh
OZ_DESKTOP_SERVER_URL=https://gateway.example.test cargo run -p desktop
```

To try the whole flow without a server, start the mock gateway and runtime in
one terminal and the app in another:

```sh
cargo run -p desktop-core --example mock_server
OZ_DESKTOP_SERVER_URL=http://127.0.0.1:<port> \
  OZ_DESKTOP_CONFIG_DIR=/tmp/oz-desktop-dev cargo run -p desktop
```

The mock approves sign-in at once and accepts audio uploads and stream
sockets; set `MOCK_AUDIO_DIR` to keep what it receives. The top of
`crates/desktop-core/examples/mock_server.rs` lists switches for failures,
such as `MOCK_STREAM=off` or dropping a socket mid-recording. `OZ_DESKTOP_CONFIG_DIR` keeps a dev run
away from your real settings file, and `OZ_DESKTOP_DATA_DIR` away from your
real recordings. The device token still goes to the system
keychain; "Unpair this computer" in Settings removes it.

To try capture alone, without the app or a server:

```sh
OZ_DESKTOP_DATA_DIR=/tmp/oz-desktop-dev cargo run -p desktop-core --example record -- 30
```

Add `--server http://127.0.0.1:<port>` to upload to the mock, and `--stream`
to stream as well.

## Recording

- Two streams, each its own mono file: `mic` (the default input) and `system`
  (Linux: the default sink's monitor through PipeWire; macOS:
  ScreenCaptureKit). Both are resampled to 16 kHz and encoded as Ogg Opus at
  32 kbit/s VBR while they record. Both share one session id and start time.
- Every start shows a reminder to tell everyone on the call. There is no way
  to turn it off.
- A missing permission (macOS: Microphone, Screen and System Audio
  Recording) blocks the start, with a button to the system setting. On Linux
  the app needs a running PipeWire.
- Low disk: below 0.5 GB free, recording pauses and says why; it goes on
  above 1 GB. Nothing unsent is removed to make room.
- Sleep: on wake within 10 minutes the same session goes on. After a longer
  sleep it ends.
- Quit or crash while recording: on the next start the open session ends,
  with what reached the disk (all but the last half second at most).

## Upload

- Each stream is cut into chunks of about 60 seconds, and always on stop.
  Each chunk goes to `POST /v1/audio` with its `stream` label,
  `capture_start`, length and the recording's `session` (id and start),
  oldest first. A runtime from before `session` existed refuses the field;
  the app then sends chunks without it.
- The queue is the chunk files on disk, so it survives restarts and offline
  time. A chunk is marked sent only after the runtime acks it. Sent chunks
  stay 48 hours, then are removed; unsent chunks are never removed.
- Retries are safe: the runtime dedupes on the chunk's content hash
  (`content_sha256`), and a waiting chunk's bytes never change.
- 401 means the computer was removed in Oz: recording stops, the queue stays,
  and the app asks you to sign in again.
- The tray shows the queue ("3 chunks waiting").

## Streaming

While recording, each stream also has its own WebSocket to
`/v1/audio/stream` with the device token, carrying the same Ogg Opus pages
the app writes to disk. The runtime acks what it stored and may send draft
lines, shown as a live transcript in the recording view ("You" for the mic,
"Call" for system audio). Drafts are for display; Oz keeps its own
transcript.

- Audio stays on disk until the runtime acks it, then counts as sent.
- If a socket drops, the app reconnects with backoff. The new socket's
  `stored_through` says how far the runtime got; anything after that, and
  the audio recorded while no socket was up, goes through `POST /v1/audio`
  with the same session. Each stretch is stored once.
- If no socket is back within 30 seconds, the unacked audio goes through
  `POST /v1/audio` anyway.
- If the runtime has no stream endpoint, or refuses the stream, the rest of
  that recording uploads in chunks only. 401 stops recording as for uploads.
- The stream client lives in `desktop-core` for now; it moves to `sdk-rust`
  once the stream contract is public (sdk-effect 1.1).

### Linux build packages

Capture adds PipeWire headers, clang (for its bindings) and cmake (for the
bundled libopus): `libpipewire-0.3-dev clang libclang-dev cmake` on Debian and
Ubuntu, `pipewire-devel clang-devel cmake` on Fedora, `pipewire clang cmake` on
Arch.

### Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Layout

- `crates/desktop-core`: sign-in, pairing, the keychain, the settings file,
  the heartbeat, capture, encoding and the on-disk spool. No UI, so its tests
  run without a display or audio devices.
- `crates/desktop`: the GPUI app (the `oz-desktop` binary) and the tray.

## How sign-in and pairing work

1. The app reads the gateway's OAuth metadata, registers as a public client,
   and opens your browser at the gateway's authorize page with PKCE. It asks
   for one scope, `device.pair`.
2. The browser comes back to `http://127.0.0.1:<random port>/callback`. The
   app checks `state`, trades the code for a token, and asks you to name the
   computer.
3. The app asks the gateway for a pairing code for this computer, then claims
   the code at the runtime the gateway names. It gets a device token back.
4. The device token goes into the OS keychain. The OAuth token is dropped.
5. From then on the app talks only to the runtime, with the device token.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md). Changes to the `/v1` wire start with
an issue in sdk-effect. Commits need a DCO sign-off. Security reports go
through [SECURITY.md](SECURITY.md), not public issues.

## License

MIT. See [LICENSE](LICENSE).
