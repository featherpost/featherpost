# UML diagrams

Diagrams that describe Featherpost from requirements to deployment. They are written in [Mermaid](https://mermaid.js.org/) inside Markdown, so GitHub renders them and changes show up in diffs.

## 1. Diagrams by development phase

| Phase | Question | Diagram | File |
|-------|----------|---------|------|
| Requirements | Who uses the system and for what? | Use case | [use-cases.md](use-cases.md) |
| Analysis | Which things exist and how are they related? | Class (domain), entity-relationship | [domain-model.md](domain-model.md) |
| Analysis | Which states can an object be in? | State machine | [states.md](states.md) |
| Design | How is the code split and what may depend on what? | Component / package | [components.md](components.md) |
| Design | Who calls whom, in which order, for one use case? | Sequence | [sequences.md](sequences.md) |
| Process | How does work move from an idea to a release? | Activity | [activities.md](activities.md) |
| Operations | What runs where? | Deployment | [deployment.md](deployment.md) |

## 2. Which diagrams a change needs

A pull request updates the diagrams its change affects, in the same PR as the code (like the rest of `docs/`).

| The change… | Update |
|-------------|--------|
| adds a user-visible feature or role | use case; a sequence for its main flow |
| adds or changes a table or relationship | entity-relationship (and [database.md](../database.md)) |
| adds a status column or a lifecycle (draft → published, pending → done) | state machine |
| adds a top-level module or changes which layer calls which | component |
| adds a flow across several modules or external services (sign-in, uploads, background jobs) | sequence |
| changes a container, host, port, volume or external service | deployment |
| changes how we branch, review, test or release | activity |

## 3. Rules for drawing

- **Mermaid only**, in fenced ` ```mermaid ` blocks. No images exported from other tools: they cannot be reviewed in a diff.
- **One diagram per `##`/`###` heading**, with one sentence above it saying what it shows.
- **Use the names in the code**: module names (`services::posts`), table names (`post_revisions`), routes (`POST /api/v1/posts/{id}/autosave`), enum values (`draft`, `published`). Never invent synonyms.
- **Mark what is not built yet.** Add `(planned)` to the label, or use a dashed arrow (`-.->`). When the code lands, remove the marker in the same PR.
- **Keep it small**: about 15 elements per diagram. Split a larger one by use case or by layer.
- **Text in English**, like the rest of `docs/`.
- **Check it renders** before pushing: GitHub's preview, the Mermaid Live Editor, or `npx -p @mermaid-js/mermaid-cli mmdc -i file.md -o /tmp/out.md`.

### Mermaid syntax used for each UML diagram

| UML diagram | Mermaid syntax | Notes |
|-------------|----------------|-------|
| Use case | `flowchart LR` | Actors as `((name))`, use cases as `([name])`, the system as a `subgraph` |
| Class | `classDiagram` | |
| Entity-relationship | `erDiagram` | |
| State machine | `stateDiagram-v2` | |
| Component / package | `flowchart TB` with `subgraph` | |
| Sequence | `sequenceDiagram` | Use `autonumber`; `alt`/`opt` for branches |
| Activity | `flowchart TD` | Decisions as `{question}` |
| Deployment | `flowchart LR` with nested `subgraph` | Nodes are machines or containers |
