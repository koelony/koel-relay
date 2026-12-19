# Releasing KoelRelay

KoelRelay is a Rust library and a small CLI. Applications such as Munia depend on it by Git
commit, so a merge to `main` can reach an app before any tag exists. This guide covers branches,
tags and how consumers pick up a change. The build and tag checks are in
[Release checks](../CONTRIBUTING.md#release-checks).

## Branches

- **`main` is where work lands**, through short-lived branches and pull requests merged with a
  merge commit. A change that applications already depend on is merged to `main` before the
  application release that needs it. A consumer never ships a commit that exists only on a
  feature branch.
- **Stacked work** targets the branch below it until that branch merges. Then retarget it to
  `main`.
- **Maintenance lines are cut only when needed.** If a released version needs a fix after `main`
  has moved on to an incompatible change, create `release/X.Y` from the `vX.Y.Z` tag. Fixes land on
  `main` first and are cherry-picked with `git cherry-pick -x`. Never merge `main` into a
  maintenance line.

## Versions and tags

- Versions follow Semantic Versioning. In `0.x`, a minor version may change the API or the wire
  format. A patch keeps both.
- A release is an annotated `vX.Y.Z` tag on `main` (or on its maintenance line) that matches
  `package.version`, with a `CHANGELOG.md` section. Tags are never moved once published. The tag
  builds the CLI archives as a draft release.
- Not every merge needs a tag. Consumers may pin an untagged `main` commit during development.
  Tag the commit a public app release uses, so its source can be found.

## Consumers

- Depend on the Git package with `default-features = false` and a full commit SHA (`rev = "…"`),
  never a branch. Update `Cargo.lock` in the same change.
- Pin a commit that is on `main` or on a tagged maintenance line.
- Before an app ships a new pin, test direct QUIC, LAN and relayed paths between the new build
  and the previous supported build. A client that implements the protocol itself, such as an
  Android JNI bridge, needs the same tests.

## Wire and admission compatibility

- Peers on the same wire format version must keep working with each other. A change to framing,
  limits or admission semantics bumps the minor version and is listed in the changelog.
- Relay services run their own pinned image and admission settings. Update them separately from
  the library, following the operator's runbook. Keep admission fail-closed during an update.
