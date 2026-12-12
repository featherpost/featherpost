//! Role checks for services. Refusals are `NotFound` so a page's existence
//! does not leak.

use crate::repo::users::User;
use crate::security::permissions::{self, Perm, Role};

use super::ServiceError;

/// The user's role (unknown stored values count as author).
pub fn role(user: &User) -> Role {
    Role::parse(&user.role)
}

/// Whether the user holds `perm`.
pub fn can(user: &User, perm: Perm) -> bool {
    permissions::allows(role(user), perm)
}

/// `Ok` when the user holds `perm`, else `NotFound`.
pub fn require(user: &User, perm: Perm) -> Result<(), ServiceError> {
    if can(user, perm) {
        Ok(())
    } else {
        Err(ServiceError::NotFound)
    }
}

/// Check `own` when the post is the user's, else `any`.
pub fn require_post(
    user: &User,
    author_id: Option<i64>,
    own: Perm,
    any: Perm,
) -> Result<(), ServiceError> {
    require(user, if author_id == Some(user.id) { own } else { any })
}

/// `Ok` for admins only.
pub fn require_admin(user: &User) -> Result<(), ServiceError> {
    if role(user) == Role::Admin {
        Ok(())
    } else {
        Err(ServiceError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: i64, role: &str) -> User {
        User {
            id,
            username: format!("u{id}"),
            display_name: format!("U{id}"),
            password_hash: None,
            role: role.to_string(),
            locale: None,
            color_mode: "system".to_string(),
            disabled_at: None,
            last_login_at: None,
        }
    }

    #[test]
    fn require_post_uses_own_or_any() {
        let author = user(2, "author");
        assert!(require_post(&author, Some(2), Perm::PostEditOwn, Perm::PostEditAny).is_ok());
        assert!(matches!(
            require_post(&author, Some(9), Perm::PostEditOwn, Perm::PostEditAny),
            Err(ServiceError::NotFound)
        ));
        assert!(matches!(
            require_post(&author, None, Perm::PostEditOwn, Perm::PostEditAny),
            Err(ServiceError::NotFound)
        ));
        let editor = user(3, "editor");
        assert!(require_post(&editor, Some(3), Perm::PostEditOwn, Perm::PostEditAny).is_ok());
        assert!(require_post(&editor, Some(9), Perm::PostEditOwn, Perm::PostEditAny).is_ok());
        assert!(require_admin(&editor).is_err());
        assert!(require_admin(&user(1, "admin")).is_ok());
    }
}
