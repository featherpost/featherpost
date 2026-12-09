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

    users {
        int id PK
        text email UK "COLLATE NOCASE"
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
        int cover_media_id FK
        int current_revision_id FK
        int current_html_version_id FK
        text deleted_at
    }
    post_revisions {
        int id PK
        int post_id FK
        text content_json "source of truth"
        text body_html
        int is_autosave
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
        text path UK
        text sha256 UK
        text mime
        int size_bytes
        text deleted_at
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
        int post_id FK
        int media_id FK
    }
    audit_log {
        int id PK
        int user_id FK
        text action
        text target
        text detail "JSON"
    }
```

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

## 3. Domain types (planned)

How the service layer will model content. Names follow the tables; field lists are indicative.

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
        +String email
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
