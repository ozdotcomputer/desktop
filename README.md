# desktop

A desktop app for macOS and Linux that records your calls for Oz. Turn
recording on during a call and it sends your microphone and the call audio to
the Oz runtime you paired it with. Oz turns the session into a transcript and
a meeting note.

It is also a template: a from-scratch Rust app, built with GPUI, that talks to
Oz only through public surfaces. Sign-in happens in your browser. The app gets
a device token, then uses the `/v1` device wire through
[sdk-rust](https://github.com/ozdotcomputer/sdk-rust).

The app lands in the first PRs.

## What we collect

- What this app sends: audio only while you have recording on, your notes for
  that session, and device heartbeats, all to the runtime you paired with.
  The `User-Agent` is `desktop/<version>`. No device, OS or host details go in
  that header.
- What it never sends: no telemetry, no analytics, nothing to third parties,
  nothing to Oz except through the runtime you paired with.
- On your machine: recorded audio stays on disk until the runtime confirms it
  has it, then for 48 hours.

Full text: <https://oz.computer/what-we-collect>.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md). Changes to the `/v1` wire start with
an issue in sdk-effect. Commits need a DCO sign-off. Security reports go
through [SECURITY.md](SECURITY.md), not public issues.

## License

MIT. See [LICENSE](LICENSE).
