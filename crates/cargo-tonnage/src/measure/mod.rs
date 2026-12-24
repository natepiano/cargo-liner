//! Measures tracked folders again after their contents change.

mod scan;
mod schedule;
mod single_names;
mod tracked;
mod worker;

#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
use anyhow::Context;

pub(crate) use self::scan::Allocation;
pub(crate) use self::schedule::MeasureLimits;
#[cfg(test)]
use self::tracked::MeasurePass;
#[cfg(test)]
use self::tracked::TrackedFolders;
pub(crate) use self::worker::MeasureWorker;
#[cfg(test)]
use crate::drive::Drive;
#[cfg(test)]
use crate::output::FolderSizes;
#[cfg(test)]
use crate::roots::Depth;

#[cfg(test)]
pub(crate) fn read_refused_root(
    drive: &Drive,
    depth: Depth,
) -> anyhow::Result<(FolderSizes, String)> {
    let mut folders = TrackedFolders::default();
    folders.discover(drive, depth)?;
    let limits = MeasureLimits::new(Duration::from_secs(10), 1.0)?;
    folders.scan_due(drive, depth, limits, MeasurePass::FirstWalkCompletion)?;
    let error = folders.refusal().context("the measure read did not fail")?;
    Ok((folders.sizes(drive.path()), error.to_string()))
}
