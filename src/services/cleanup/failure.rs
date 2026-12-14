//! Why a run failed, stored as a code the admin is told in their
//! language, or as plain text.

/// Why a run failed, when it is one the admin is told in their language.
/// Its [`code`](Failure::code) is what `cleanup_runs.error` and the
/// `error` param of the `cleanup.finished` notification hold; any other
/// failure is stored as plain text ([`failure_text`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A write found the disk full (Recompress large originals).
    DiskFull,
    /// Compact the database: the disk has less free space than the
    /// database takes.
    VacuumNoRoom,
    /// Compact the database: the database is over [`vacuum::MAX_BYTES`].
    VacuumTooBig,
}

impl Failure {
    pub const ALL: [Failure; 3] = [
        Failure::DiskFull,
        Failure::VacuumNoRoom,
        Failure::VacuumTooBig,
    ];

    /// The stored code.
    pub fn code(self) -> &'static str {
        match self {
            Failure::DiskFull => "disk_full",
            Failure::VacuumNoRoom => "vacuum_no_room",
            Failure::VacuumTooBig => "vacuum_too_big",
        }
    }

    /// The failure stored as `code`.
    pub fn from_code(code: &str) -> Option<Failure> {
        Failure::ALL.into_iter().find(|f| f.code() == code)
    }

    /// The admin catalog key of its reason (`storage.error.<code>`).
    pub fn key(self) -> &'static str {
        match self {
            Failure::DiskFull => "storage.error.disk_full",
            Failure::VacuumNoRoom => "storage.error.vacuum_no_room",
            Failure::VacuumTooBig => "storage.error.vacuum_too_big",
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Failure::DiskFull => "the disk is full",
            Failure::VacuumNoRoom => "not enough free disk to compact the database",
            Failure::VacuumTooBig => "the database is too big to compact",
        })
    }
}

impl std::error::Error for Failure {}

/// What `cleanup_runs.error` stores for `err`: the code of a [`Failure`]
/// anywhere in its chain, or of a write that found the disk full; else
/// the error's text.
pub fn failure_text(err: &anyhow::Error) -> String {
    for cause in err.chain() {
        if let Some(failure) = cause.downcast_ref::<Failure>() {
            return failure.code().to_string();
        }
        if cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)
        {
            return Failure::DiskFull.code().to_string();
        }
    }
    format!("{err:#}")
}

/// The admin catalog key of a stored run error, when it is a known code.
pub fn failure_key(error: &str) -> Option<&'static str> {
    Failure::from_code(error).map(Failure::key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_stored_as_codes() {
        for failure in Failure::ALL {
            assert_eq!(Failure::from_code(failure.code()), Some(failure));
            assert_eq!(failure_key(failure.code()), Some(failure.key()));
            let err = anyhow::Error::new(failure).context("while running");
            assert_eq!(failure_text(&err), failure.code());
        }
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let err = anyhow::Error::new(full).context("cannot write");
        assert_eq!(failure_text(&err), "disk_full");
        let err = anyhow::anyhow!("boom").context("cannot read");
        assert_eq!(failure_text(&err), "cannot read: boom");
        assert_eq!(failure_key("cannot read: boom"), None);
    }
}
