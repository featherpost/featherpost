# Featherpost documentation

Engineering documentation for Featherpost. Start with the system design, then read the document for the area you are working on.

| Document | What it covers |
|----------|----------------|
| [System design](system-design.md) | Goals, requirements, scope, deployment modes, security model, storage and backup, theme store |
| [Architecture](architecture.md) | Code layout, layers, request flow, rendering, import and theme pipelines, background jobs |
| [Database](database.md) | SQLite setup, migrations policy, current schema, naming rules |
| [HTTP API & CLI](api.md) | Hosts, routes, status codes, versioned JSON API, CLI commands, configuration reference |
| [UML diagrams](uml/README.md) | Use case, domain model, state, component, sequence, activity (development process) and deployment diagrams in Mermaid |
| [Security](security.md) | Threat model, trust boundaries, controls (auth, sessions, CSRF, uploads, themes, secrets), review checklist |
| [Themes](themes.md) | Theme contract v1: layout, manifest and options, strings, helpers, context variables, escaping, assets, upload rules, the theme tools |
| [Theme authoring](theme-authoring.md) | For theme authors: the theme kit (`fpost-theme new`, `dev`, `check`, `pack`), CI, upload and activation, common errors |
| [Conventions](conventions.md) | Rust style, code organization (folders and layers), SQL, frontend, testing, Git workflow, commits, releases |
| [Benchmarks](benchmarks.md) | Performance targets, methodology, results |
| [Decision log](decisions.md) | Key decisions with dates and reasons |
| [Releasing](releasing.md) | Release checklist |
| [Operations](operations.md) | Runbooks: monitoring, a full disk, a damaged database, alerts that stopped, changing a host or a secret |

## Status

Alpha. The work through M17 (server, admin, editor, public blog, dashboard, maintenance, themes, HTML posts, import, theme kit, images, fonts, storage alerts, backups, full-copy download and restore, roles and invites, Google sign-in) is implemented, and so are the About page, the audit log page, theme download, page views, the reset to defaults and the heartbeat; the current version is **0.4.0-rc.11**. There is no separate 0.3.0 release: its work ships in 0.4.0. Sections marked **(planned)** describe the agreed design for later milestones; they become **(implemented)** when the code lands.

## Keeping docs current

- A pull request that changes behaviour described here updates the document in the same PR.
- Schema changes update [database.md](database.md); new routes update [api.md](api.md).
- Changes to flows, states, modules or deployment update the matching [UML diagram](uml/README.md#2-which-diagrams-a-change-needs).
- Significant decisions get an entry in [decisions.md](decisions.md).
