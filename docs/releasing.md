# Releasing

Checklist for a release. Only the maintainer pushes tags and creates releases. Replace `<version>` with the number, for example `0.1.0`.

1. The final chain is green on `main`: `cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked && npm --prefix web ci && npm --prefix web run licenses && npm --prefix web test && npm --prefix web run build`.
2. Generate the upgrade fixture and commit it (see [the fixtures README](../tests/fixtures/upgrade/README.md)): `cargo run --example upgrade_fixture -- tests/fixtures/upgrade/v<version>.db`. Never edit or regenerate an existing fixture: `tests/fixtures/upgrade/v0.1.0.db` is already committed, so this step applies from the next release on.
3. In `CHANGELOG.md`, replace `UNRELEASED-DATE` with the release date and check the version links at the bottom.
4. Bump `version` in `Cargo.toml` if needed, and check that `cargo run -- --version` prints `fpost <version>`.
5. Create a signed tag and push it: `git tag -s v<version>` then `git push origin v<version>`.
6. Watch the release-image workflow: it stops unless the tag matches the version in `Cargo.toml` and every Rust check (the CI workflow) passes on the tagged commit; then, on a native runner per architecture, it builds the image, runs the smoke test on it (deployment modes, the real editor bundle, theme check) and only then pushes amd64 and arm64. Then check that the image has amd64 and arm64: `docker buildx imagetools inspect ghcr.io/featherpost/featherpost:<version>`.
7. Create a GitHub release with the matching `CHANGELOG.md` section.
8. Run the pushed image through the smoke test: `sh scripts/smoke-modes.sh --image ghcr.io/featherpost/featherpost:<version>`.

## Release candidates

A release candidate is tagged `v<version>-rc.<n>`, for example `v0.2.0-rc.1`, and follows the checklist above with these differences:

- Skip step 2 (the upgrade fixture) and step 3 (the CHANGELOG date): both belong to the final release. The changes stay under `[Unreleased]`.
- Step 4 sets `version` to the candidate, for example `0.2.0-rc.1`.
- The release-image workflow publishes only `ghcr.io/featherpost/featherpost:<version>-rc.<n>`; it does not move `latest` or the `<major>.<minor>` tag.
- Step 7 creates the GitHub release as a pre-release.
- The READMEs name the candidate's full tag (status line, Quick start, `FEATHERPOST_VERSION`, `theme check`), because `<major>.<minor>` has no image before the first final release of a series: move them to each new candidate, and back to `<major>.<minor>` in the final release.

## fpostctl

`fpostctl` lives in its own repository, [featherpost/fpostctl](https://github.com/featherpost/fpostctl), with its own version and its own `vX.Y.Z` tags; its README says how to release it. Releasing the server does not release it. When a server release changes a file in `deploy/`, copy that file to fpostctl's `deploy/` too: fpostctl embeds them and tests against them.

fpostctl 0.1.0-rc.1 was built from this repository; its release and its `fpostctl-v0.1.0-rc.1` tag have been removed. The server's update check still skips tags that are not `vX.Y.Z`.
