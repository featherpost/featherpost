//! `fpost create-admin`: the first account, or a password reset.

use anyhow::{Context, bail};

use featherpost::db;
use featherpost::security::passwords::PasswordProblem;
use featherpost::services::{self, ServiceError};

pub(crate) async fn create_admin(
    database: &db::Db,
    username: &str,
    name: Option<&str>,
) -> anyhow::Result<()> {
    // Typed at a terminal: do not echo. Piped (scripts, `docker exec -T`): first line.
    let password = if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        rpassword::prompt_password("Password: ").context("cannot read the password")?
    } else {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("cannot read the password from stdin")?;
        line
    };
    let password = password.trim_end_matches(['\r', '\n']);
    let name = name.unwrap_or_else(|| username.trim().split('@').next().unwrap_or_default());
    match services::users::create_or_reset_admin(database, username, name, password).await {
        Ok(services::users::AdminOutcome::Created) => println!("Administrator created."),
        Ok(services::users::AdminOutcome::Reset { role, disabled }) => {
            println!("Password reset; all sessions of this account were signed out.");
            for line in reset_notes(&role, disabled) {
                println!("{line}");
            }
        }
        Err(ServiceError::Password(problem)) => bail!("{}", password_message(problem)),
        Err(ServiceError::InvalidInput(key)) => bail!("{}", input_message(key)),
        Err(ServiceError::OtherAdminExists(existing)) => bail!(
            "an account already exists ({existing}); invite more people from the admin's Thành viên (Members) screen, or run create-admin with an existing username to reset its password"
        ),
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

fn password_message(problem: PasswordProblem) -> &'static str {
    match problem {
        PasswordProblem::TooShort => "the password needs at least 12 characters",
        PasswordProblem::TooLong => "the password is too long",
        PasswordProblem::TooCommon => "this password is too common; choose another",
    }
}

fn input_message(key: &str) -> &'static str {
    match key {
        "error.username" => "use 3 to 64 letters, digits and . _ - @ for the username",
        "error.display_name" => "enter a name of up to 80 characters",
        _ => "invalid input",
    }
}

/// What `create-admin` did not change on an existing account: it resets
/// the password only, so an author stays an author and a locked account
/// stays locked.
fn reset_notes(role: &str, disabled: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if role != "admin" {
        notes.push(format!(
            "Note: this account is still an {role}, not an administrator; an administrator can change its role in Members (Thành viên)."
        ));
    }
    if disabled {
        notes.push(
            "Note: this account is locked and cannot sign in; an administrator can unlock it in Members (Thành viên).".to_string(),
        );
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_admin_says_what_a_reset_left_unchanged() {
        assert!(reset_notes("admin", false).is_empty());
        let notes = reset_notes("author", true);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("still an author"), "{notes:?}");
        assert!(notes[1].contains("locked"), "{notes:?}");
        assert!(reset_notes("editor", false)[0].contains("still an editor"));
    }
}
