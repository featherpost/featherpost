# Featherpost documentation

Engineering documentation for Featherpost. Start with the system design, then read the document for the area you are working on.

| Document | What it covers |
|----------|----------------|
| [System design](system-design.md) | Goals, requirements, scope, deployment modes, security model, storage and backup, theme store |
| [Architecture](architecture.md) | Code layout, layers, request flow, rendering, import and theme pipelines, background jobs |
| [Database](database.md) | SQLite setup, migrations policy, current and planned schema, naming rules |
| [HTTP API & CLI](api.md) | Hosts, routes, status codes, CLI commands, configuration reference |
| [Conventions](conventions.md) | Rust, SQL and frontend code style, testing, Git workflow, commits, releases |
| [Benchmarks](benchmarks.md) | Performance targets, methodology, results |
| [Decision log](decisions.md) | Key decisions with dates and reasons |

## Status

Pre-alpha. Milestone **M0** (server skeleton, host routing, SQLite, Docker, CI) is implemented. Sections marked **(planned)** describe the agreed design for later milestones; they become **(implemented)** when the code lands.

## Keeping docs current

- A pull request that changes behaviour described here updates the document in the same PR.
- Schema changes update [database.md](database.md); new routes update [api.md](api.md).
- Significant decisions get an entry in [decisions.md](decisions.md).
