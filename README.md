# desktop

A desktop app for macOS and Linux that records your calls for Oz. Turn
recording on during a call and it sends your microphone and the call audio to
the Oz runtime you paired it with. Oz turns the session into a transcript and
a meeting note.

It is also a template: a from-scratch Rust app, built with GPUI, that talks to
Oz only through public surfaces. Sign-in happens in your browser. The app gets
a device token, then uses the `/v1` device wire through
[sdk-rust](https://github.com/ozdotcomputer/sdk-rust).

This version signs in, pairs the computer, sends heartbeats and sits in the
tray. Recording, capture, sessions and meeting notes come in later versions.

## What we collect

- What this app sends: audio only while you have recording on, your notes for
  that session, and device heartbeats, all to the runtime you paired with.
  Heartbeats from this version carry no fields. To pair, it also sends sign-in
  requests, this computer's name and its host name to the Oz server you enter.
  Requests the app makes itself carry the `User-Agent` `desktop/<version>`;
  requests through sdk-rust (heartbeats) carry `sdk-rust/<version>`. No
  device, OS or host details go in that header.
- What it never sends: no telemetry, no analytics, nothing to third parties,
  nothing to Oz except the sign-in and pairing above and the runtime you
  paired with.
- On your machine: the device token is in the OS keychain. The runtime
  address, runtime id, device id and computer name are in `config.json` in the
  platform config dir. Recorded audio, once recording exists, stays on disk
  until the runtime confirms it has it, then for 48 hours. This version
  records nothing.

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

The mock approves sign-in at once. `OZ_DESKTOP_CONFIG_DIR` keeps a dev run
away from your real settings file. The device token still goes to the system
keychain; "Unpair this computer" in Settings removes it.

### Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Layout

- `crates/desktop-core`: sign-in, pairing, the keychain, the settings file and
  the heartbeat. No UI, so its tests run without a display.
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
