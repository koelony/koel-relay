# Contributing to KoelRelay

Use a Rustup checkout with the platform C toolchain described in the [README](README.md).
Keep pull requests focused. Include the platform, revision and a synthetic
fixture or command when reporting a transport issue. Use
[GitHub Issues](https://github.com/koelony/koel-relay/issues) for public feedback
and [Security](SECURITY.md) to report a vulnerability privately.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets --all-features
cargo check --locked --no-default-features --lib
```

## Release checks

For branches, tags and how applications pin a commit, see
[Releasing KoelRelay](docs/releasing.md).

The CLI release workflow runs automatically on pull requests that change
release inputs. After merging, run **CLI release → Run workflow** on
`main` for an artifact-only dry run. Review the three platform archives and
`SHA256SUMS` from that run and confirm its commit is the one you intend to tag.

To change the release version, edit `package.version` in `Cargo.toml`, let
`cargo check` update `Cargo.lock`, and add a matching section to
[CHANGELOG.md](CHANGELOG.md). Before creating any tag on the reviewed commit,
run `python3 scripts/release.py check --tag <prospective-tag>` (Python 3.11+).
An annotated `v*` tag that matches the Cargo version triggers a draft release.
The workflow marks version suffixes such as `-preview.2` as prereleases.
Review the generated draft's downloads and notes in GitHub before publishing.
