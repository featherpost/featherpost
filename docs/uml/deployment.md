# Deployment diagrams

What runs where. The files are in [`deploy/`](../../deploy/); the modes are described in [system design §4](../system-design.md#4-deployment-modes).

## 1. `split` mode on one VPS

The default for a server: three hosts, Caddy in front, one app container.

```mermaid
flowchart LR
    reader([Reader browser])
    admin([Admin browser])
    subgraph vps["VPS: Docker host"]
        subgraph caddyc["container: caddy:2.11-alpine"]
            caddy["Caddy<br/>:80, :443 TCP/UDP<br/>TLS, HSTS, compression"]
        end
        subgraph appc["container: featherpost (distroless, non-root, read-only)"]
            app["fpost serve<br/>:3000, memory 256 MB"]
        end
        subgraph data["volume: /srv/featherpost/data"]
            dbf[("featherpost.db<br/>SQLite WAL")]
            files["media/ pages/ themes/ tmp/"]
        end
        litestream["container: litestream (planned)"]
    end
    s3[("S3-compatible storage (planned)")]
    smtp["SMTP server"]
    tg["Telegram Bot API"]
    google["Google OIDC (optional)"]
    monitor["Heartbeat monitor, e.g. Healthchecks.io (optional)"]
    ghcr["ghcr.io/featherpost/featherpost"]

    reader -- "https blog.example.com" --> caddy
    reader -- "https pages.example.com" --> caddy
    admin -- "https admin.example.com" --> caddy
    caddy -- "http :3000 (blog, admin, pages host, /media included)" --> app
    app --> dbf
    app --> files
    app -.-> smtp
    app -.-> tg
    app -.-> google
    app -. "POST HEARTBEAT_URL" .-> monitor
    litestream -.-> dbf
    litestream -.-> s3
    vps -. "docker compose pull" .-> ghcr
```

Only Caddy publishes ports. The app is reachable only inside the Docker network. Caddy has no access to the data volume: the app serves stored images (`/media/…`) and HTML post files itself, with their headers.

## 2. `single` mode

One hostname. Admin under `/admin`, HTML posts under `/p/` with a CSP sandbox.

```mermaid
flowchart LR
    browser([Reader or admin browser])
    subgraph vps["VPS: Docker host"]
        caddy["Caddy<br/>blog.example.com"]
        app["featherpost<br/>public + admin router, pages under /p/"]
        files["data: media/ pages/"]
    end
    browser -- "https /, /posts/…, /admin…" --> caddy
    browser -- "https /p/… (CSP sandbox)" --> caddy
    caddy -- "/, /admin, /api, /p/, /media" --> app
    app --> files
```

## 3. Behind an existing reverse proxy

For servers that already run Nginx, Traefik or another proxy (`docker-compose.no-proxy.yml`).

```mermaid
flowchart LR
    browser([Browsers])
    proxy["Existing reverse proxy<br/>(TLS, the operator's config)"]
    subgraph docker["Docker"]
        app["featherpost :3000"]
        files["data volume"]
    end
    browser --> proxy
    proxy -- "blog, admin and pages hosts (or /p/), /media included" --> app
    app --> files
```

## 4. Build and delivery

Nothing is compiled on the server ([decision 4](../decisions.md)).

```mermaid
flowchart LR
    dev([Developer]) -- "push, PR" --> gh["GitHub repository"]
    gh --> ci["CI workflow<br/>fmt, clippy, test, deny, docker smoke"]
    gh -- "tag vX.Y.Z" --> rel["release-image workflow<br/>amd64 + arm64 native runners"]
    rel --> ghcr[("GHCR image")]
    ghcr -- "docker compose pull" --> vps["Self-hosted servers"]
```
