//! Installing a theme from an uploaded zip, and deleting a version.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use serde_json::json;
use tokio::sync::SemaphorePermit;

use fp_theme::check::{CheckedZip, ZipCheckError, check_zip};

use super::keys::{Key, parse_key};
use super::listing::InstalledTheme;
use super::options::options_setting;
use super::{ThemeParts, active_key, internal, invalid, refused};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::users::User;
use crate::services::{ServiceError, archive_key, staging};

/// An upload that passed every check, its files written to a temporary
/// folder next to where they will live.
struct Staged {
    name: String,
    version: String,
    tmp: PathBuf,
    size_bytes: u64,
    file_count: u64,
    sha256: String,
}

/// A checked zip refused with exactly the key and detail an upload gets:
/// the library's codes mapped to the admin catalog keys.
fn zip_refused(err: ZipCheckError) -> ServiceError {
    match err {
        ZipCheckError::TooLarge => refused("error.theme_too_large", None),
        ZipCheckError::Archive(err) => refused(archive_key(&err), err.path().map(str::to_string)),
        ZipCheckError::Theme(err) => invalid(&err),
    }
}

/// Write the files of `checked` to `themes/.tmp-<random>/` (directly in
/// `themes/`, where the maintenance sweep finds a leftover). On failure the
/// temporary folder is removed.
fn write_staged(themes_dir: &Path, checked: CheckedZip) -> anyhow::Result<Staged> {
    let tmp = staging::temp_dir_in(themes_dir);
    let size_bytes = staging::write_files(
        &tmp,
        checked
            .files
            .iter()
            .map(|(path, bytes)| (path.as_str(), &bytes[..])),
    )?;
    Ok(Staged {
        name: checked.theme.name().to_string(),
        version: checked.theme.version().to_string(),
        tmp,
        size_bytes,
        file_count: checked.files.len() as u64,
        sha256: checked.sha256,
    })
}

/// Install a theme from an uploaded zip. Nothing is installed unless every
/// check passes: the zip is safe, the theme loads, every template renders
/// with the samples, and that name and version is not installed yet.
///
/// The files are written to a temporary folder, then the row is inserted
/// and the folder renamed to `<version>/` inside one transaction. The
/// write pool has one connection, so two uploads of the same version are
/// serialised there: the second insert finds the row and is refused.
///
/// `permit` is the heavy upload slot ([`staging::upload_permit`]): it
/// moves into each blocking step (unpack and check, write) and comes back
/// with its result, so it stays taken until that work ends even when the
/// caller's future is dropped, and is held until the install is done.
pub async fn install(
    parts: &ThemeParts<'_>,
    actor: &User,
    zip: &[u8],
    permit: SemaphorePermit<'static>,
) -> Result<InstalledTheme, ServiceError> {
    install_zip(parts, actor, Bytes::copy_from_slice(zip), None, permit).await
}

/// [`install`] for a zip of the theme store, which must hold the `wanted`
/// (name, version). The audit entry says where it came from.
pub(crate) async fn install_from_store(
    parts: &ThemeParts<'_>,
    actor: &User,
    zip: Bytes,
    wanted: (&str, &str),
    permit: SemaphorePermit<'static>,
) -> Result<InstalledTheme, ServiceError> {
    install_zip(parts, actor, zip, Some(wanted), permit).await
}

async fn install_zip(
    parts: &ThemeParts<'_>,
    actor: &User,
    zip: Bytes,
    store: Option<(&str, &str)>,
    permit: SemaphorePermit<'static>,
) -> Result<InstalledTheme, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (checked, permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        // Unpacking (up to 50 MiB in memory) and the sample renders take
        // the image work slot, so they never add to an image decode's peak.
        let checked = staging::image_work_permit_blocking().map(|_work| check_zip(&zip));
        (checked, permit)
    })
    .await
    .map_err(internal)?;
    let checked = checked?.map_err(zip_refused)?;
    let warnings = fp_theme::report::upload_warnings(&checked);
    let (name, version) = (checked.theme.name(), checked.theme.version());
    if store.is_some_and(|wanted| wanted != (name, version)) {
        return Err(refused("error.store_mismatch", None));
    }
    if repo::themes::find(&parts.db.read, name, version)
        .await?
        .is_some()
    {
        return Err(refused(
            "error.theme_exists",
            Some(format!("{name} {version}")),
        ));
    }

    let themes_dir = parts.themes_dir.clone();
    let (staged, _permit) =
        tokio::task::spawn_blocking(move || (write_staged(&themes_dir, checked), permit))
            .await
            .map_err(internal)?;
    let staged = staged?;
    let result = commit_install(parts, actor, &staged, store.is_some()).await;
    if result.is_err() {
        staging::remove_dir(&staged.tmp);
    }
    result.map(|theme| InstalledTheme { warnings, ..theme })
}

/// Record the staged version and move its files into place.
async fn commit_install(
    parts: &ThemeParts<'_>,
    actor: &User,
    staged: &Staged,
    from_store: bool,
) -> Result<InstalledTheme, ServiceError> {
    let (name, version) = (staged.name.as_str(), staged.version.as_str());
    let key = format!("{name}@{version}");
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let inserted = repo::themes::insert(
        &mut *tx,
        &repo::themes::NewTheme {
            name,
            version,
            size_bytes: i64::try_from(staged.size_bytes).unwrap_or(i64::MAX),
            file_count: i64::try_from(staged.file_count).unwrap_or(i64::MAX),
            sha256: &staged.sha256,
            installed_by: Some(actor.id),
        },
    )
    .await?;
    if !inserted {
        return Err(refused(
            "error.theme_exists",
            Some(format!("{name} {version}")),
        ));
    }
    let target = parts.version_dir(name, version);
    // The row did not exist, so a folder already there is left over from an
    // interrupted install or delete: it is replaced.
    staging::move_into_place(&staged.tmp, &target)?;
    let finish = async {
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "theme.install",
            Some(&format!("theme:{key}")),
            &json!({
                "name": name,
                "version": version,
                "size": staged.size_bytes,
                "files": staged.file_count,
                "sha256": staged.sha256,
                "source": if from_store { "store" } else { "upload" },
            }),
        )
        .await?;
        notifications::raise(
            &mut tx,
            "theme.installed",
            Severity::Info,
            &json!({ "name": name, "version": version }),
            None,
            false,
            &Channels::default(),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        Ok::<_, ServiceError>(())
    };
    if let Err(err) = finish.await {
        staging::remove_dir(&target);
        return Err(err);
    }
    let installed_at = repo::themes::find(&parts.db.read, name, version)
        .await?
        .map(|row| row.installed_at);
    Ok(InstalledTheme {
        key,
        name: name.to_string(),
        version: version.to_string(),
        builtin: false,
        active: false,
        size_bytes: staged.size_bytes,
        file_count: staged.file_count,
        installed_at,
        sha256: staged.sha256.clone(),
        warnings: Vec::new(),
    })
}

/// Delete an uploaded version that is not active: its row, its files, and
/// the saved options of its name when no version of that name remains.
pub async fn delete(parts: &ThemeParts<'_>, actor: &User, key: &str) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (name, version) = match parse_key(key).ok_or(ServiceError::NotFound)? {
        Key::Builtin => return Err(refused("error.theme_builtin", None)),
        Key::Uploaded { name, version } => (name, version),
    };
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    if active_key(&mut *tx).await? == key || parts.active().key() == key {
        return Err(refused("error.theme_in_use", None));
    }
    if !repo::themes::delete(&mut *tx, name, version).await? {
        return Err(ServiceError::NotFound);
    }
    let last = repo::themes::count_versions(&mut *tx, name).await? == 0;
    if last {
        repo::settings::delete(&mut *tx, &options_setting(name)).await?;
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "theme.delete",
        Some(&format!("theme:{key}")),
        &json!({ "name": name, "version": version }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;

    if parts.preview().is_some_and(|t| t.key() == key) {
        parts.set_preview(None);
    }
    // The row goes first: a folder left by a failure here is replaced by
    // the next install of this version.
    staging::remove_dir(&parts.version_dir(name, version));
    if last {
        // Only when empty; a concurrent upload's temporary folder keeps it.
        let _ = std::fs::remove_dir(parts.themes_dir.clone().join(name));
    }
    Ok(())
}
