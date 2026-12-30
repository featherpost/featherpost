# Domain model

## 1. Entity-relationship (database)

The schema from [database.md §5](../database.md#5-table-overview): content first, then the operations tables. Only key columns are shown; database.md is the source of truth for the full column list.

```mermaid
erDiagram
    users ||--o{ user_identities : "signs in with"
    users ||--o{ sessions : has
    users ||--o{ posts : writes
    users ||--o{ media : uploads
    users ||--o{ audit_log : "is recorded in"
    posts ||--o{ post_revisions : "text versions"
    posts ||--o{ html_page_versions : "HTML versions"
    posts ||--o{ post_tags : ""
    tags ||--o{ post_tags : ""
    posts ||--o{ post_media : ""
    media ||--o{ post_media : ""
    media |o--o{ posts : "is cover of"
    posts |o..o| about_page : "holds it (placement about)"
    posts |o..o| portfolio_page : "holds it (placement portfolio)"
    posts ||--o{ post_views : "is opened"

    users {
        int id PK
        text username UK "COLLATE NOCASE"
        text display_name
        text password_hash "NULL = Google only"
        text role "admin, editor, author"
        text locale "en, vi, NULL = browser"
        text color_mode "light, dark, system"
        text password_changed_at
        text disabled_at
        text last_login_at
    }
    user_identities {
        int id PK
        int user_id FK
        text provider
        text subject "OIDC sub"
        text email "a label only"
        text last_login_at
    }
    sessions {
        text id PK "SHA-256 of the cookie value"
        int user_id FK
        text last_seen_at "idle timeout 7 days"
        text expires_at "absolute, 30 days"
    }
    posts {
        int id PK
        text kind "text, html"
        text slug UK
        text status "draft, scheduled, published"
        text published_at
        int author_id FK
        int cover_media_id FK
        int current_revision_id FK
        int current_html_version_id FK "HTML posts"
        text deleted_at
        text placement "post, about, about_old, portfolio, portfolio_old"
    }
    about_page {
        int id PK "always 1"
        text content_changed_at "set by triggers"
        text source_name "last upload"
        int source_content_id "its revision or version"
    }
    portfolio_page {
        int id PK "always 1"
        text content_changed_at "set by triggers"
        text source_name "last upload"
        int source_content_id "its version"
        text pdf_sha256 "file pages/cv/sha256.pdf"
        text pdf_name
        int pdf_size
        text pdf_uploaded_at
        text pdf_checked_at "stale when content is newer"
        text pdf_label "download button text"
        int link_to_blog "switch"
        int in_blog_menu "switch"
        text host "its own domain, NULL = /portfolio"
    }
    post_revisions {
        int id PK
        int post_id FK
        text content_json "source of truth"
        text body_html
        text body_text
        text fonts_used "JSON array"
        int is_autosave "at most one per post"
    }
    html_page_versions {
        int id PK
        int post_id FK
        int version
        text entry_file
        int file_count
        int size_bytes
    }
    media {
        int id PK
        text sha256 UK "content address"
        text path UK "aa/sha256.ext under DATA_DIR/media"
        text mime "png, jpeg, gif, webp"
        int size_bytes
        int width
        int height
        text original_name
        int uploaded_by FK
        text variants "JSON, NULL = not processed"
        int clean "metadata removed"
    }
    tags {
        int id PK
        text slug UK
        text name
    }
    post_tags {
        int post_id FK
        int tag_id FK
    }
    post_media {
        int post_id FK "cascade on purge"
        int media_id FK "restrict"
    }
    post_views {
        int post_id PK
        text day PK "site time zone"
        int views
    }
    site_views {
        text day PK
        int views "every page"
    }
    referrer_views {
        text day PK
        text host PK "empty = the rest"
        int views
    }
    audit_log {
        int id PK
        int user_id FK
        text action
        text target
        text detail "JSON"
    }
```

`posts.placement` is `post` for every ordinary post, `about` for the one post that is the About page (a partial unique index allows one) and `about_old` for a page that was replaced or deleted (always in the trash). `about_page` has one row with the page's upload details. `portfolio` and `portfolio_old` are the same for the portfolio, whose row in `portfolio_page` also holds its PDF, its links with the blog and its domain.

### Operations tables

Accounts' links, themes, notices, storage tools and backups.

```mermaid
erDiagram
    users |o--o{ account_links : "resets, or joined by"
    users |o--o{ account_links : issues
    users |o--o{ themes : installs
    users |o--o{ notifications : "is told (NULL = administrators)"
    users |o--o{ cleanup_runs : starts
    users |o--o{ backup_runs : starts
    notifications ||--o{ notification_deliveries : "is sent as"
    backup_objects ||--o{ backup_manifest_packs : "manifest needs pack"
    backup_objects ||--o{ backup_files : "pack holds"

    account_links {
        int id PK
        text kind "invite, reset"
        text token_hash UK "SHA-256"
        int user_id FK
        text email "invite only"
        text role "invite only"
        int created_by FK
        text expires_at
        text used_at
        text revoked_at
    }
    themes {
        int id PK
        text name "unique with version"
        text version
        text sha256 "of the zip"
        int installed_by FK
    }
    notifications {
        int id PK
        text kind
        text severity "info, warning, critical"
        int user_id FK
        text read_at
    }
    notification_deliveries {
        int id PK
        int notification_id FK
        text channel "email, telegram"
        text status "pending, sent, failed"
        int attempts
    }
    cleanup_runs {
        int id PK
        text tool
        text status "running, done, failed, interrupted"
        int started_by FK
    }
    backup_runs {
        int id PK
        text kind "scheduled, manual, restore_check, export"
        text status "running, success, skipped, failed, interrupted"
        int started_by FK
    }
    backup_objects {
        int id PK
        text kind "snapshot, manifest, pack"
        text name "unique with destination"
    }
    backup_manifest_packs {
        int manifest_id PK
        int pack_id PK
    }
    backup_files {
        text path PK
        int pack_id FK
    }
```

Tables without relationships: `settings` (key/value), `site_images` (logo, icon and cover, the bytes in the row), `site_views` and `referrer_views` (drawn above), `content_version` (one counter that triggers bump on content writes, so a scheduled backup can skip) and `posts_fts` (FTS5 index over posts). The blog's fonts are embedded in the binary, not in a table.

## 2. Core types (impl.)

Types that exist in the code today.

```mermaid
classDiagram
    class Config {
        +DeployMode mode
        +Option~String~ public_host
        +Option~String~ admin_host
        +Option~String~ pages_host
        +SocketAddr bind_addr
        +PathBuf data_dir
        +PathBuf database_path
        +usize worker_threads
        +from_env() Result~Config~
        +classify(host) Site
    }
    class DeployMode {
        <<enumeration>>
        Split
        Single
        Local
    }
    class Site {
        <<enumeration>>
        Public
        Admin
        Pages
        Combined
        Unknown
    }
    class AppState {
        +Arc~Config~ cfg
        +Db db
    }
    class Db {
        +SqlitePool read
        +SqlitePool write
        +ping() Result
        +close()
    }
    AppState o-- Config
    AppState *-- Db
    Config --> DeployMode
    Config ..> Site : classify() returns
```

### Post core (impl.)

The types `services::posts` and `render::doc` work with (milestone M3).

```mermaid
classDiagram
    class Post {
        +i64 id
        +Option~String~ slug
        +String title
        +String status
        +Option~String~ published_at
        +Option~i64~ current_revision_id
        +Option~String~ deleted_at
    }
    class Revision {
        +i64 id
        +String content_json
        +String body_html
        +String body_text
        +bool is_autosave
    }
    class Tag {
        +String slug
        +String name
    }
    class Draft {
        +str title
        +str summary
        +Option~str~ slug
        +str content_json
        +Vec~str~ tags
    }
    class Page~T~ {
        +Vec~T~ items
        +i64 total
        +u32 page
        +u32 per_page
        +pages() u32
    }
    class Rendered {
        +String html
        +String text
        +Vec~String~ fonts
    }
    Post "1" *-- "1..*" Revision : current_revision_id
    Post "0..*" -- "0..*" Tag : post_tags
    Draft ..> Revision : save() creates
    Revision ..> Rendered : body rendered by render/doc/
```

## 3. Domain types (conceptual)

How the parts of the content relate. Names follow the tables; field lists are indicative. In the code `kind` and `status` are strings that the database checks, not enums, and `Role` is `security::permissions::Role`.

```mermaid
classDiagram
    class Post {
        +i64 id
        +PostKind kind
        +String slug
        +PostStatus status
        +Option~DateTime~ published_at
        +Option~DateTime~ deleted_at
        +publish(at)
        +schedule(at)
        +trash()
        +restore()
    }
    class PostKind {
        <<enumeration>>
        Text
        Html
    }
    class PostStatus {
        <<enumeration>>
        Draft
        Scheduled
        Published
    }
    class Revision {
        +i64 id
        +Doc content
        +String body_html
        +bool is_autosave
    }
    class HtmlPageVersion {
        +i64 id
        +u32 version
        +String entry_file
    }
    class Media {
        +i64 id
        +String path
        +String sha256
        +String mime
    }
    class Tag {
        +String slug
        +String name
    }
    class User {
        +i64 id
        +String username
        +Role role
    }
    class Role {
        <<enumeration>>
        Admin
        Editor
        Author
    }
    Post --> PostKind
    Post --> PostStatus
    Post "1" *-- "many" Revision : kind = Text
    Post "1" *-- "many" HtmlPageVersion : kind = Html
    Post "many" o-- "many" Tag
    Post "many" o-- "many" Media
    Post "many" --> "1" User : author
    User --> Role
```
