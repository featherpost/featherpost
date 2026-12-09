# Component diagrams

The rules behind these diagrams are in [conventions §2](../conventions.md#2-code-organization); the module list is in [architecture §2](../architecture.md#2-code-layout). Solid boxes exist today; boxes marked (planned) do not.

## 1. Layers and allowed dependencies

Arrows mean "may call". Anything not drawn is not allowed.

```mermaid
flowchart TB
    subgraph entry["Entry and wiring"]
        main["main.rs<br/>CLI"]
        app["app.rs<br/>AppState, router"]
        config["config.rs"]
        db["db.rs<br/>SQLite pools"]
    end
    subgraph http["HTTP layer"]
        web["web/<br/>public, admin, health"]
        api["web/api/v1/ (planned)"]
    end
    jobs["jobs/ (planned)<br/>scheduler, storage monitor, maintenance"]
    subgraph domain["Domain layer"]
        services["services/"]
        import["import/ (planned)"]
    end
    repo["repo/<br/>SQL per aggregate"]
    subgraph blocks["Building blocks"]
        render["render/<br/>i18n, admin templates"]
        storage["storage/ (planned)"]
        security["security/ (planned)"]
        notify["notify/ (planned)"]
    end

    main --> app
    main --> config
    main --> db
    main -.-> jobs
    app --> web
    app -.-> api
    web --> services
    api -.-> services
    web --> render
    web -.-> security
    jobs -.-> services
    services --> repo
    import -.-> repo
    services -.-> render
    services -.-> storage
    services -.-> security
    services -.-> notify
    import -.-> storage
    import -.-> render
    repo --> db
```

## 2. HTTP layer

How a request reaches a handler. Each module exposes `routes()`; the parent merges them.

```mermaid
flowchart LR
    router["app::router"] --> healthz["web::health<br/>GET /healthz"]
    router --> dispatch{"dispatch by Host<br/>config::classify"}
    dispatch -->|Site::Public| public["web::public::routes"]
    dispatch -->|Site::Admin| admin["web::admin::routes"]
    dispatch -->|Site::Combined| both["public + admin"]
    dispatch -->|Site::Unknown| e421["421 Misdirected Request"]
    admin -.-> apiv1["web::api::v1::routes (planned)"]
    both -.-> apiv1
    public --> pubmods["posts, tags, search, feeds (planned)"]
    admin --> admmods["posts, media, themes, storage, settings (planned)"]
```

## 3. Rendering pipeline (partly impl.)

Components involved in turning stored content into a page. `render::doc` and `render::sanitize` exist; Markdown, themes and the page cache are planned.

```mermaid
flowchart LR
    tiptap["TipTap JSON<br/>post_revisions.content_json"] --> doc["render::doc<br/>allow-list (impl.)"]
    md["Markdown import"] --> markdown["render::markdown<br/>comrak"] --> doc
    doc --> sanitize["render::sanitize<br/>ammonia (impl.)"]
    sanitize --> stored["body_html, body_text"]
    stored --> theme["render::theme<br/>minijinja, active theme"]
    theme --> cache["page cache<br/>moka"]
    cache --> response["HTTP response"]
```
