## What does this change?

<!-- Short description. Link the issue: Closes #123 -->

## How was it tested?

<!-- Tests added/updated, manual steps -->

## Checklist

- [ ] `cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked` passes
- [ ] Commits are signed off (`git commit -s`) per the DCO
- [ ] New migrations are added as new files (released migrations are never edited)
- [ ] Docs / CHANGELOG updated if user-visible
- [ ] UML diagrams in `docs/uml/` updated if flows, states, modules, tables or deployment changed
- [ ] Security checklist (`docs/security.md` §5) walked if auth, uploads, rendering, themes, routes or outbound requests changed
