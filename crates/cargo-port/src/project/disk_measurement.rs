use std::path::Path;

/// The measurement state of a project's disk total and parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiskMeasurement {
    /// No disk measurement has arrived.
    #[default]
    NotMeasured,
    /// The total is known, but its parts have not arrived.
    TotalOnly(u64),
    /// The total and both parts come from one measurement.
    Measured {
        total:  u64,
        target: u64,
        other:  u64,
    },
}

impl DiskMeasurement {
    pub(crate) fn update_total(&mut self, path: &Path, total: u64) {
        if !matches!(self, Self::Measured { .. }) || (total == 0 && !path.exists()) {
            *self = Self::TotalOnly(total);
        }
    }

    pub(crate) const fn update_breakdown(&mut self, total: u64, target: u64, other: u64) {
        *self = Self::Measured {
            total,
            target,
            other,
        };
    }

    pub(crate) const fn total(self) -> Option<u64> {
        match self {
            Self::NotMeasured => None,
            Self::TotalOnly(total) | Self::Measured { total, .. } => Some(total),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DiskMeasurement;

    #[test]
    fn zero_total_clears_the_breakdown_only_for_a_missing_path() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let measured = DiskMeasurement::Measured {
            total:  7,
            target: 5,
            other:  2,
        };
        let mut disk = measured;
        disk.update_total(directory.path(), 0);
        assert_eq!(disk, measured);
        disk.update_total(&directory.path().join("missing"), 0);
        assert_eq!(disk, DiskMeasurement::TotalOnly(0));
        Ok(())
    }

    #[test]
    fn zero_breakdown_is_a_complete_measurement() {
        let mut disk = DiskMeasurement::TotalOnly(0);
        disk.update_breakdown(0, 0, 0);
        assert_eq!(
            disk,
            DiskMeasurement::Measured {
                total:  0,
                target: 0,
                other:  0,
            }
        );
    }
}
