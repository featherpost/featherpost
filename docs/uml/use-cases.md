# Use case diagrams

Requirements IDs (R1–R8) refer to [system design §2](../system-design.md#2-requirements). Everything here is implemented unless marked (planned).

## 1. Actors

| Actor | Who | Since |
|-------|-----|-------|
| Reader | anonymous visitor of the public blog | v0.1 |
| Administrator | owner of the blog; full access | v0.1 |
| Editor | additional account: edits, publishes and purges anybody's posts, uploads HTML posts, manages images | v0.4 |
| Author | additional account: writes, publishes and trashes their own posts, imports Markdown, uploads images | v0.4 |
| Operator | person who installs and upgrades the server (often the administrator) | v0.1 |
| Scheduler | the app's own background jobs, acting on time | v0.1 |
| Google | OIDC identity provider | v0.4 (sign-in, invites, linking) |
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
    editor((Editor))
    author((Author))
    scheduler((Scheduler))
    subgraph content["Featherpost: admin, content"]
        write([Write a rich-text post])
        autosave([Autosave draft])
        importf([Import .md / .html / folder / zip])
        publish([Publish or schedule a post])
        media([Manage media])
        trash([Restore or purge from trash])
        revisions([Restore a revision])
        stats([See page views])
    end
    admin --> write
    admin --> importf
    admin --> publish
    admin --> media
    admin --> trash
    admin --> revisions
    admin --> stats
    editor --> write
    editor --> importf
    editor --> publish
    editor --> media
    editor --> trash
    editor --> revisions
    editor --> stats
    author --> write
    author --> importf
    author --> publish
    author --> media
    author --> stats
    scheduler --> publish
    write -. includes .-> autosave
    importf -. creates a draft for .-> write
```

An editor acts on everybody's posts and images and may upload HTML posts; an author acts on their own posts only (Markdown imports, no HTML posts), uses every image of the library but deletes only their own, and may restore their trashed posts but not purge them; the page views an author sees are those of their own posts. Permissions: [security §4.4](../security.md#44-authorization).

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
        reset([Reset to defaults, keeping posts and images])
        about([Manage the About page])
        portfolio([Manage the portfolio, its PDF and its domain])
        importf([Import .md / .html / folder / zip])
        storage([Watch storage and clean up])
        notify([Receive notifications])
        audit([Read the audit log])
        users([Manage members: invite, role, lock, reset link])
        join([Join through an invite link<br/>with the invited Google account])
        link([Link or unlink a Google account])
        account([Manage own account])
    end
    member((Editor / Author))
    member --> join
    member --> signin
    member --> account
    member --> link
    admin --> link
    join -. verify email .- google
    link -. Google account .- google
    member --> notify
    admin --> account
    operator --> setup
    admin --> signin
    admin --> theme
    admin --> settings
    admin --> reset
    admin --> about
    about -. upload content .-> importf
    admin --> portfolio
    portfolio -. upload content .-> importf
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
        migrate([Run migrations])
        health([Check health])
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
