# Contributing

Thanks for helping. PRs are welcome.

## Wire changes start in sdk-effect

The app talks to Oz through the public `/v1` wire, using
[sdk-rust](https://github.com/ozdotcomputer/sdk-rust). The wire itself is
defined in [sdk-effect](https://github.com/ozdotcomputer/sdk-effect). If a
change needs a new endpoint, field, error or header, open an issue there first.
PRs here that need a wire change without an agreed contract issue are closed
with a pointer back to sdk-effect.

App features, capture, UI, docs, tests and tooling do not need a contract
issue.

## Sign your commits (DCO)

Every commit needs a `Signed-off-by` line certifying the
[Developer Certificate of Origin](https://developercertificate.org/):

```sh
git commit -s
```

The DCO check blocks merges without it. There is no CLA.

## Local checks

Stable Rust:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Questions

Ask in the Discord for preview builders: https://discord.gg/BMjMadg2V2. GitHub issues are
for bugs and feature requests.

## Conduct

This project follows the [Contributor Covenant](CODE_OF_CONDUCT.md).
