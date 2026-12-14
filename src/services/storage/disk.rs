//! Reading the data disk and its level.

use std::path::Path;

use super::StorageParts;

/// Below this many free bytes the disk is [`Level::Blocked`] whatever its
/// percent (500 MB, decimal).
pub const MIN_FREE: u64 = 500_000_000;

/// One reading of the data disk, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiskUsage {
    pub total: u64,
    /// Available to unprivileged users (`f_bavail`).
    pub free: u64,
    /// `total - free`.
    pub used: u64,
}

impl DiskUsage {
    /// A reading of `total` bytes with `free` available.
    pub fn new(total: u64, free: u64) -> Self {
        Self {
            total,
            free,
            used: total.saturating_sub(free),
        }
    }

    /// Used share of the disk, floored to a whole percent (0 for an empty
    /// total).
    pub fn percent(&self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        let p = u128::from(self.used) * 100 / u128::from(self.total);
        u8::try_from(p.min(100)).unwrap_or(100)
    }

    /// `used / total >= percent / 100`, exactly.
    fn at_least(&self, percent: u128) -> bool {
        u128::from(self.used) * 100 >= u128::from(self.total) * percent
    }
}

/// How full the disk is, lowest first.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Below 80 %.
    Ok,
    /// From 80 %.
    Warning,
    /// From 90 %.
    Critical,
    /// From 95 %, or less than [`MIN_FREE`] bytes free: uploads are refused.
    Blocked,
}

impl Level {
    /// The stored form (settings, notification params).
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Critical => "critical",
            Self::Blocked => "blocked",
        }
    }

    /// The level of a stored code.
    pub fn from_code(code: &str) -> Option<Level> {
        match code {
            "ok" => Some(Self::Ok),
            "warning" => Some(Self::Warning),
            "critical" => Some(Self::Critical),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }
}

/// The level of a reading, from the exact used ratio and the free bytes.
/// A reading with no total (nothing known) is [`Level::Ok`].
pub fn level(usage: &DiskUsage) -> Level {
    if usage.total == 0 {
        Level::Ok
    } else if usage.free < MIN_FREE || usage.at_least(95) {
        Level::Blocked
    } else if usage.at_least(90) {
        Level::Critical
    } else if usage.at_least(80) {
        Level::Warning
    } else {
        Level::Ok
    }
}

/// Read the disk holding `path`.
pub fn disk_usage(path: &Path) -> std::io::Result<DiskUsage> {
    let st = rustix::fs::statvfs(path)?;
    let total = st.f_blocks.saturating_mul(st.f_frsize);
    let free = st.f_bavail.saturating_mul(st.f_frsize);
    Ok(DiskUsage::new(total, free))
}

/// Read the data disk (the probe when one is set).
pub fn read_disk(parts: &StorageParts) -> std::io::Result<DiskUsage> {
    let probe = *parts.probe.read().unwrap_or_else(|p| p.into_inner());
    match probe {
        Some(usage) => Ok(usage),
        None => disk_usage(parts.data_dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    /// A reading of `total` bytes with `used_permyriad` / 10 000 used.
    fn at(total: u64, used_permyriad: u64) -> DiskUsage {
        let used = total / 10_000 * used_permyriad;
        DiskUsage::new(total, total - used)
    }

    #[test]
    fn levels_at_every_boundary() {
        let total = 1000 * GB;
        assert_eq!(level(&at(total, 7_999)), Level::Ok);
        assert_eq!(level(&at(total, 8_000)), Level::Warning);
        assert_eq!(level(&at(total, 8_999)), Level::Warning);
        assert_eq!(level(&at(total, 9_000)), Level::Critical);
        assert_eq!(level(&at(total, 9_499)), Level::Critical);
        assert_eq!(level(&at(total, 9_500)), Level::Blocked);
    }

    #[test]
    fn the_level_uses_the_exact_ratio() {
        // 79.9999… % is still ok, though it is close to 80.
        let usage = DiskUsage::new(1000 * GB, 200 * GB + 1);
        assert_eq!(level(&usage), Level::Ok);
        assert_eq!(usage.percent(), 79);
    }

    #[test]
    fn little_free_space_is_blocked_whatever_the_percent() {
        assert_eq!(
            level(&DiskUsage::new(998_000_000, 499_000_000)),
            Level::Blocked
        );
        assert_eq!(
            level(&DiskUsage::new(1_000_000_000, 500_000_000)),
            Level::Ok
        );
    }

    #[test]
    fn percent_is_floored() {
        assert_eq!(at(1000 * GB, 8_290).percent(), 82);
        assert_eq!(DiskUsage::new(40 * GB, 7_200_000_000).percent(), 82);
    }

    #[test]
    fn an_empty_total_is_ok_and_zero_percent() {
        let usage = DiskUsage::new(0, 0);
        assert_eq!(usage.percent(), 0);
        assert_eq!(level(&usage), Level::Ok);
    }

    #[test]
    fn level_codes_round_trip() {
        for l in [Level::Ok, Level::Warning, Level::Critical, Level::Blocked] {
            assert_eq!(Level::from_code(l.code()), Some(l));
            assert_eq!(
                serde_json::to_string(&l).unwrap(),
                format!("\"{}\"", l.code())
            );
        }
        assert_eq!(Level::from_code("nope"), None);
        assert!(Level::Ok < Level::Warning && Level::Critical < Level::Blocked);
    }

    #[test]
    fn the_real_disk_can_be_read() {
        let usage = disk_usage(Path::new(".")).unwrap();
        assert!(usage.total > 0);
        assert_eq!(usage.used, usage.total - usage.free);
    }
}
