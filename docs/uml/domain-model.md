# Domain model

## 1. Entity-relationship (database)

The planned schema from [database.md §5](../database.md#5-planned-schema). Only key columns are shown; database.md is the source of truth for the full column list.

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
    }
    user_identities {
        int id PK
        int user_id FK
        text provider
        text subject "OIDC sub"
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
        int cover_media_id FK "v0.3"
        int current_revision_id FK
        int current_html_version_id FK "HTML posts"
        text deleted_at
        text placement "post, about, about_old"
    }
    about_page {
        int id PK "always 1"
        text content_changed_at "set by triggers"
        text source_name "last upload"
        int source_content_id "its revision or version"
        text pdf_sha256 "file pages/cv/sha256.pdf"
        text pdf_name
        int pdf_size
        text pdf_uploaded_at
        text pdf_checked_at "stale when content is newer"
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
        text dir_path
        text entry_file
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
        text deleted_at "v0.3"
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

`posts.placement` is `post` for every ordinary post, `about` for the one post that is the About page (a partial unique index allows one) and `about_old` for a page replaced by one of the other kind (always in the trash). `about_page` has one row with the page's upload and PDF details.

Tables without relationships: `settings` (key/value), `fonts`, `notifications`, `posts_fts` (FTS5 index over posts).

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

## 3. Domain types (planned)

How the service layer will model content. Names follow the tables; field lists are indicative. `Post`, `Revision` and `Tag` exist since M3 (see §2), with status as a string rather than an enum; the rest is planned.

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
        +PathBuf dir_path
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
