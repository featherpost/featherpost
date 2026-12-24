# Activity diagrams: development process

How work moves from an idea to a release. The written rules are in [conventions](../conventions.md) (§5 testing, §6 Git workflow, §7 releases, §8 documentation) and [CONTRIBUTING.md](../../CONTRIBUTING.md).

## 1. From idea to merged change

```mermaid
flowchart TD
    start([Idea, bug report or feature request]) --> issue[Open or pick an issue]
    issue --> branch[Create branch<br/>feat/ fix/ docs/ chore/ refactor/]
    branch --> test[Write a failing test]
    test --> code[Write code until the test passes]
    code --> local[cargo fmt, clippy and test, all with --workspace]
    local --> green{All green?}
    green -- no --> code
    green -- yes --> docs[Update docs, UML diagrams, CHANGELOG]
    docs --> pr[Open PR: Conventional Commit title,<br/>template and checklists]
    pr --> ci[CI: fmt, clippy, tests, cargo-deny, editor bundle<br/>#40;only those the change needs#41;]
    ci --> cigreen{CI green?}
    cigreen -- no --> code
    cigreen -- yes --> merge[Squash merge]
    merge --> done([main stays releasable])
```

## 2. Release

```mermaid
flowchart TD
    start([Maintainer decides to release]) --> main[main is green]
    main --> ver[Choose version by SemVer<br/>breaking change before 1.0 = minor]
    ver --> changelog[Move Unreleased to vX.Y.Z in CHANGELOG<br/>with upgrade notes]
    changelog --> bump[Bump Cargo.toml version]
    bump --> prr[PR chore: release vX.Y.Z] --> merged[Merge]
    merged --> tag[Tag vX.Y.Z on main and push]
    tag --> build[release-image workflow:<br/>amd64 and arm64 on native runners]
    build --> ok{Build and smoke test pass?}
    ok -- no --> fix[Fix on main, new patch version] --> ver
    ok -- yes --> push[Push to GHCR :X.Y.Z, :X.Y, :latest]
    push --> gh[GitHub release with changelog notes]
    gh --> done([Operators pull the new image])
```

## 3. Operator upgrade

```mermaid
flowchart TD
    start([New release announced]) --> notes[Read changelog and upgrade notes]
    notes --> pull[docker compose pull]
    pull --> up[docker compose up -d]
    up --> backup[App backs up the database<br/>VACUUM INTO before migrating]
    backup --> migrate[Apply migrations]
    migrate --> mok{Migrations succeed?}
    mok -- no --> stop[App exits with an error;<br/>backup file is kept] --> rollback[Pin the previous image version<br/>and restore the backup]
    mok -- yes --> health{healthcheck passes?}
    health -- no --> rollback
    health -- yes --> done([Running the new version])
```

## 4. Security vulnerability

```mermaid
flowchart TD
    report([Private report via GitHub]) --> ack[Acknowledge within 7 days]
    ack --> triage{Reproducible and in scope?}
    triage -- no --> explain[Explain to the reporter and close]
    triage -- yes --> advisory[Draft security advisory, private fork]
    advisory --> fix[Fix with a regression test]
    fix --> release[Patch release, follow §2]
    release --> publish[Publish advisory, CVE if relevant,<br/>credit reporter]
    publish --> log[CHANGELOG Security section]
```
