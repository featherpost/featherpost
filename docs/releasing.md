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

## fpostctl

`fpostctl` (the `crates/fp-ctl` crate) has its own version and its own tags, `fpostctl-v<version>`, apart from the server's `v<version>`. Releasing one does not release the other.

1. The final chain is green on `main` (step 1 above).
2. In `crates/fp-ctl/CHANGELOG.md`, rename `[Unreleased]` to `[<version>] - <date>`, and add a fresh `[Unreleased]` above it. Check the version links at the bottom.
3. Set `version` in `crates/fp-ctl/Cargo.toml`, and check that `cargo run -p fp-ctl -- --version` prints `fpostctl <version>`. Commit `Cargo.lock` with it.
4. Create a signed tag and push it: `git tag -s fpostctl-v<version>` then `git push origin fpostctl-v<version>`.
5. Watch the release-fpostctl workflow: it stops unless the tag matches the version in `crates/fp-ctl/Cargo.toml` and every Rust check passes on the tagged commit. It then builds `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` on Linux runners and `aarch64-apple-darwin` on a Mac runner, runs `fpostctl --version` from each archive, and creates the GitHub release with `fpostctl-<target>.tar.gz` for each target, `SHA256SUMS`, and the changelog section as the notes. A tag with a dash, such as `fpostctl-v0.2.0-rc.1`, makes a pre-release.
6. Download one archive from the release and check it against `SHA256SUMS`.

A release candidate, for example `fpostctl-v0.1.0-rc.1`, follows the same steps with `<version>` set to `0.1.0-rc.1`. Unlike the server's candidates it needs its own changelog section: the workflow takes the notes from the section named after the tag and stops when there is none. For the next candidate or the final release, rename that section to the new version and date, and add what changed since.
