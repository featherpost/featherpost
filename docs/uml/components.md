# Component diagrams

The rules behind these diagrams are in [conventions §2](../conventions.md#2-code-organization); the module list is in [architecture §2](../architecture.md#2-code-layout). Solid boxes exist today; boxes marked (planned) do not.

## 1. Layers and allowed dependencies

Arrows mean "may call". Anything not drawn is not allowed.

```mermaid
flowchart TB
    subgraph entry["Entry and wiring"]
        main["main.rs, cli/<br/>CLI"]
        app["app.rs<br/>AppState, router"]
        config["config/"]
        db["db.rs<br/>SQLite pools"]
    end
    subgraph http["HTTP layer"]
        web["web/<br/>public, admin, pages, health, metrics"]
        api["web/api/v1/<br/>posts, media"]
    end
    jobs["jobs/<br/>scheduler, maintenance, media_variants, storage, notify,<br/>backup, cleanup, update_check, views, heartbeat"]
    page_cache["page_cache.rs<br/>rendered public pages"]
    subgraph domain["Domain layer"]
        services["services/<br/>posts, media, import, themes, accounts,<br/>backup, storage, notifications, …"]
    end
    repo["repo/<br/>SQL per aggregate"]
    subgraph blocks["Building blocks"]
        render["render/<br/>documents, Markdown, i18n, admin templates, fonts"]
        security["security/<br/>passwords, tokens, permissions, rate limit"]
        notify["notify/ (planned: webhooks)"]
    end

    main --> app
    main --> config
    main --> db
    main --> jobs
    app --> web
    app --> api
    web --> services
    api --> services
    web --> render
    web --> security
    web --> page_cache
    web --> config
    jobs --> services
    jobs --> db
    jobs --> page_cache
    services --> repo
    services --> render
    services --> security
    services --> db
    services --> config
    services -.-> notify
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
    dispatch -->|Site::Pages| pages["web::pages::routes"]
    dispatch -->|Site::Combined| both["public + admin, pages under /p"]
    dispatch -->|Site::Unknown| e421["421 Misdirected Request"]
    admin --> apiv1["web::api::routes<br/>/api/v1"]
    both --> apiv1
    public --> pubmods["home, posts, about, tags, search, feeds, assets"]
    public --> media["web::media<br/>GET /media/{aa}/{file}"]
    admin --> media
    admin --> admmods["posts, import, images library, blog and themes, stats,<br/>storage, backup, members, audit, notifications, settings"]
```

## 3. Rendering pipeline (impl.)

Components involved in turning stored content into a page. Imported Markdown becomes editor JSON first, so it goes through the same allow-list and sanitiser as text typed in the editor.

```mermaid
flowchart LR
    tiptap["TipTap JSON<br/>post_revisions.content_json"] --> doc["render::doc<br/>allow-list (impl.)"]
    md["Markdown import<br/>services::import"] --> markdown["render::markdown<br/>pulldown-cmark, front_matter (impl.)"] --> tiptap
    doc --> sanitize["render::sanitize<br/>ammonia (impl.)"]
    sanitize --> stored["body_html, body_text"]
    stored --> theme["fp_theme (crate)<br/>minijinja, built-in default theme (impl.)"]
    theme --> cache["page_cache<br/>in-memory, 32 MiB (impl.)"]
    cache --> response["HTTP response"]
```

## 4. Media store (impl.)

Who writes, cleans, references, serves and removes stored images. Files are content-addressed under `DATA_DIR/media/` (named by the hash of the uploaded bytes); rows live in `media` and `post_media`.

```mermaid
flowchart LR
    confirm["services::import<br/>confirm"] -->|"check_image, store_file<br/>(.tmp-*, image_clean, hard link)"| files[("DATA_DIR/media/<br/>aa/sha256.ext<br/>aa/sha256-w.webp")]
    confirm -->|"upsert, in the draft's transaction"| repo["repo::media<br/>media, post_media"]
    library["services::library<br/>upload, alt, delete when unused"] -->|"check_image, store_file"| files
    library -->|"row, audit"| repo
    library -.->|"Notify"| job["jobs::media_variants<br/>one image at a time"]
    confirm -.->|"Notify"| job
    job -->|"clean v0.2 files, variants::make<br/>(40 MP; pixels budget 180 MiB by default,<br/>MEDIA_DECODE_BUDGET_MIB; image work slot)"| files
    job -->|"variants JSON, clean, attempts"| repo
    posts["services::posts<br/>create, save, autosave, restore, cover"] -->|"sync_refs: add post_media"| repo
    purge["services::posts::purge"] -->|"release_for_purge (in tx)"| repo
    purge -->|"remove_unused_files<br/>(after commit, under the write connection)"| files
    serve["web::media<br/>exact names, nosniff, sandbox CSP"] -->|"FileBody (web::files)"| files
    doc["render::doc + sanitize"] -->|"accepts src = media_url only"| url["render::media_url"]
    serve --> url
    pages["web::public<br/>text post pages"] -->|"services::media_html<br/>width, height, srcset"| repo
```

## 5. Crates (impl.)

The Cargo workspace. The theme library sits under the server; the theme kit is a separate binary beside it that uses the same library. Arrows mean "depends on".

```mermaid
flowchart TB
    subgraph server["featherpost (root package)"]
        services["services::themes<br/>install, activate, options, preview"]
        web["web<br/>public site, admin, CSP headers"]
        cli["main.rs<br/>fpost theme check"]
    end
    subgraph kit["fp-theme-kit (binary fpost-theme)"]
        new["new<br/>embedded starter/"]
        dev["dev<br/>axum preview, sample data"]
        kcheck["check"]
        pack["pack"]
    end
    subgraph lib["fp-theme (library, no HTTP, database or runtime)"]
        check["check::check_zip<br/>limits, no-JS rule, sample renders"]
        theme["theme<br/>load, options, render, samples"]
        archive["archive<br/>safe zip reader"]
        csp["csp<br/>public, asset, sandbox"]
        report["folder, pack, report<br/>walk, deterministic zip, text and JSON"]
    end

    services --> check
    services --> theme
    web --> theme
    web --> csp
    cli --> report
    kcheck --> report
    pack --> report
    dev --> report
    dev --> theme
    dev --> csp
    new --> theme
    report --> check
    check --> archive
    check --> theme
```

The server turns on the library's `builtin` feature (the embedded default theme); the kit does not. The Docker image contains only the server.
