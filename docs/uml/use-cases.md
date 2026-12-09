# Use case diagrams

Requirements IDs (R1–R8) refer to [system design §2](../system-design.md#2-requirements). Everything here is planned unless marked (impl.).

## 1. Actors

| Actor | Who | Since |
|-------|-----|-------|
| Reader | anonymous visitor of the public blog | v0.1 |
| Administrator | owner of the blog; full access | v0.1 |
| Editor, Author | additional accounts with limited rights | v0.4 |
| Operator | person who installs and upgrades the server (often the administrator) | v0.1 |
| Scheduler | the app's own background jobs, acting on time | v0.1 |
| Google | OIDC identity provider | v0.1 (optional) |
| Alert channels | SMTP server, Telegram | v0.1 |

## 2. Reader (public site)

```mermaid
flowchart LR
    reader((Reader))
    subgraph public["Featherpost: public site"]
        list([Browse post list])
        read([Read a post])
        html([View an HTML post])
        tags([Browse by tag])
        search([Search posts])
        feed([Subscribe via RSS])
    end
    reader --> list
    reader --> read
    reader --> tags
    reader --> search
    reader --> feed
    html -. extends .-> read
```

## 3. Administrator: content

```mermaid
flowchart LR
    admin((Administrator))
    editor((Editor / Author<br/>v0.4))
    scheduler((Scheduler))
    subgraph content["Featherpost: admin, content"]
        write([Write a rich-text post])
        autosave([Autosave draft])
        importf([Import .md / .html / folder / zip])
        publish([Publish or schedule a post])
        media([Manage media])
        trash([Restore or purge from trash])
        revisions([Restore a revision])
    end
    admin --> write
    admin --> importf
    admin --> publish
    admin --> media
    admin --> trash
    admin --> revisions
    editor --> write
    editor --> publish
    scheduler --> publish
    write -. includes .-> autosave
    importf -. creates a draft for .-> write
```

## 4. Administrator: site and operations

```mermaid
flowchart LR
    admin((Administrator))
    operator((Operator))
    google((Google))
    alerts((Alert channels))
    scheduler((Scheduler))
    subgraph site["Featherpost: admin, site"]
        signin([Sign in])
        setup([First-run setup])
        theme([Install, preview and activate a theme])
        settings([Change settings])
        storage([Watch storage and clean up])
        notify([Receive notifications])
        audit([Read the audit log])
        users([Manage users<br/>v0.4])
    end
    operator --> setup
    admin --> signin
    admin --> theme
    admin --> settings
    admin --> storage
    admin --> audit
    admin --> users
    admin --> notify
    signin -. Google sign-in .- google
    scheduler --> storage
    notify --- alerts
```

## 5. Operator

```mermaid
flowchart LR
    operator((Operator))
    registry((GHCR image registry))
    subgraph ops["Featherpost: operations"]
        install([Install with Docker Compose])
        upgrade([Upgrade to a new version])
        migrate([Run migrations<br/>impl.])
        health([Check health<br/>impl.])
        backup([Configure off-site backup])
        restore([Restore from backup])
    end
    operator --> install
    operator --> upgrade
    operator --> backup
    operator --> restore
    install -. includes .-> migrate
    upgrade -. includes .-> migrate
    upgrade -. includes .-> health
    install --- registry
    upgrade --- registry
```
