# Contributing to Featherpost

Thanks for your interest! Issues and pull requests are welcome, in English or Vietnamese.

## Development setup

Requirements: Rust 1.100 (pinned in `rust-toolchain.toml`; rustup installs it automatically), and Node 24 for the editor bundle in `web/` (without it the server builds and runs, but the editor does not load). Docker is optional (only needed to test the image).

```bash
npm --prefix web ci && npm --prefix web run build   # the editor bundle
cargo run                    # starts on http://localhost:3000 (DEPLOY_MODE=local, data in ./data)
cargo fmt --all
# the full chain, every crate of the workspace (unit + HTTP integration tests):
cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked
npm --prefix web run licenses && npm --prefix web test
docker build -t featherpost:dev .
```

Database changes go in `migrations/` as new, numbered files (`0002_add_posts.sql`, ...). Never edit a migration that has been released.

## Pull requests

The full rules are in [docs/conventions.md §6.1](docs/conventions.md#61-pull-request-flow). In short:

- Keep PRs focused; open an issue first for larger changes.
- The PR title is a Conventional Commit line; PRs are squash-merged once CI is green.
- CI must pass: formatting, clippy (no warnings), tests, license/advisory checks (`cargo-deny`) and, before each release, a Docker smoke test.
- Use [Conventional Commits](https://www.conventionalcommits.org/) for commit messages, e.g. `feat: add tag pages`, `fix(admin): ...`. Breaking changes use `feat!:`.
- Add tests for new behaviour.
- New dependencies must be permissively licensed (see `deny.toml`).

## Developer Certificate of Origin (DCO)

By contributing you certify the [Developer Certificate of Origin](https://developercertificate.org/): you wrote the change or otherwise have the right to submit it under the project's licenses. Sign off each commit:

```bash
git commit -s -m "feat: something useful"
# adds: Signed-off-by: Your Name <you@example.com>
```

## License

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Featherpost by you is licensed under `AGPL-3.0-only` ([LICENSE](LICENSE)), without any additional terms or conditions.

## Code of conduct

This project follows the [Contributor Covenant](CODE_OF_CONDUCT.md).
