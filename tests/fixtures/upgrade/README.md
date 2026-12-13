# Release upgrade fixtures

Each release adds one database, `v<version>.db`, built with the current
migrations:

```sh
cargo run --example upgrade_fixture -- tests/fixtures/upgrade/v<version>.db
```

Fixtures are never edited or regenerated: they stand for what a real
installation of that release holds. `tests/upgrade.rs` copies every fixture
to a temporary directory, opens it with the current code (which runs the
pending migrations), checks that the content still renders and counts
correctly, and checks that the original file is byte for byte unchanged.

Every fixture holds the same content:

- administrator `admin@example.com`;
- site title "Upgrade fixture", language `vi`;
- published post "Xin chào" (`xin-chao`) with tags `Hà Nội` and `rust`, an h2
  heading "Mở đầu" and a paragraph;
- one draft, one post scheduled in 2099 and one post in the trash.

| File | Release | Notes |
|------|---------|-------|
| `v0.1.0.db` | 0.1.0 | First release; migrations up to the first tag. |

Opening a fixture runs the migrations added since its release, so the test
also checks the copy taken before migrating: one `pre-migrate-*.db` file,
holding the fixture's four posts. A fixture of the newest release has no
pending migration until the next one is added; skip that check for it then.
