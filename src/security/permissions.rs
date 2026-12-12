//! Roles and the permission table. Pure data: no users, no errors.

/// A member's role, as stored in `users.role`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Admin,
    Editor,
    Author,
}

impl Role {
    /// Parse a stored role. Anything unknown is an author (least privilege).
    pub fn parse(value: &str) -> Role {
        match value {
            "admin" => Role::Admin,
            "editor" => Role::Editor,
            _ => Role::Author,
        }
    }

    /// The value stored in `users.role`.
    pub fn code(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Editor => "editor",
            Role::Author => "author",
        }
    }
}

/// Something a role may or may not do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Perm {
    PostCreate,
    PostEditOwn,
    PostEditAny,
    PostPublishOwn,
    PostPublishAny,
    PostTrashOwn,
    PostTrashAny,
    PostRestoreOwn,
    PostRestoreAny,
    PostPurge,
    HtmlPostUpload,
    ImportText,
    ImportHtml,
    MediaUpload,
    MediaDeleteOwn,
    MediaDeleteAny,
    TagCreate,
    TagManage,
    /// Blog section: info, logo, theme, fonts, theme upload.
    BlogManage,
    StorageManage,
    BackupManage,
    ExportDownload,
    /// Alerts, upload limits, system, Google sign-in config.
    SettingsManage,
    UserManage,
    AuditView,
    SystemNotices,
}

/// Whether `role` holds `perm`.
pub fn allows(role: Role, perm: Perm) -> bool {
    use Perm::*;
    matches!(
        (role, perm),
        (Role::Admin, _)
            | (
                Role::Editor,
                PostCreate
                    | PostEditOwn
                    | PostEditAny
                    | PostPublishOwn
                    | PostPublishAny
                    | PostTrashOwn
                    | PostTrashAny
                    | PostRestoreOwn
                    | PostRestoreAny
                    | PostPurge
                    | HtmlPostUpload
                    | ImportText
                    | ImportHtml
                    | MediaUpload
                    | MediaDeleteOwn
                    | MediaDeleteAny
                    | TagCreate
                    | TagManage
            )
            | (
                Role::Author,
                PostCreate
                    | PostEditOwn
                    | PostPublishOwn
                    | PostTrashOwn
                    | PostRestoreOwn
                    | ImportText
                    | MediaUpload
                    | MediaDeleteOwn
                    | TagCreate
            )
    )
}

#[cfg(test)]
mod tests {
    use super::Perm::*;
    use super::*;

    #[test]
    fn matrix_matches_spec() {
        let rows: &[(Perm, bool, bool, bool)] = &[
            (PostCreate, true, true, true),
            (PostEditOwn, true, true, true),
            (PostPublishOwn, true, true, true),
            (PostTrashOwn, true, true, true),
            (PostRestoreOwn, true, true, true),
            (PostEditAny, true, true, false),
            (PostPublishAny, true, true, false),
            (PostTrashAny, true, true, false),
            (PostRestoreAny, true, true, false),
            (PostPurge, true, true, false),
            (HtmlPostUpload, true, true, false),
            (ImportHtml, true, true, false),
            (ImportText, true, true, true),
            (MediaUpload, true, true, true),
            (MediaDeleteOwn, true, true, true),
            (MediaDeleteAny, true, true, false),
            (TagCreate, true, true, true),
            (TagManage, true, true, false),
            (BlogManage, true, false, false),
            (StorageManage, true, false, false),
            (BackupManage, true, false, false),
            (ExportDownload, true, false, false),
            (SettingsManage, true, false, false),
            (UserManage, true, false, false),
            (AuditView, true, false, false),
            (SystemNotices, true, false, false),
        ];
        for &(perm, admin, editor, author) in rows {
            assert_eq!(allows(Role::Admin, perm), admin, "admin {perm:?}");
            assert_eq!(allows(Role::Editor, perm), editor, "editor {perm:?}");
            assert_eq!(allows(Role::Author, perm), author, "author {perm:?}");
        }
    }

    #[test]
    fn unknown_role_is_author() {
        assert_eq!(Role::parse("root"), Role::Author);
        assert_eq!(Role::parse("editor"), Role::Editor);
        assert_eq!(Role::parse("admin"), Role::Admin);
        assert_eq!(Role::Editor.code(), "editor");
    }
}
