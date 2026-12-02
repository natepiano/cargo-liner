//! Starts the drive workers, the control socket and the sizes publisher.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;

use anyhow::Context;

use crate::config::Config;
use crate::control::ControlSocket;
use crate::drive::DriveWorker;
use crate::drive::WorkerSettings;
use crate::output::DriveIndex;
use crate::output::Publisher;

/// Start the drive and control threads. Write the sizes file on this thread.
pub(crate) fn serve(config_path: &Path) -> anyhow::Result<()> {
    let config = Config::read(config_path).context("read settings for serve")?;
    let control = Arc::new(ControlSocket::bind(config.runtime_directory())?);
    let settings = WorkerSettings {
        keep_bytes: config.keep_bytes(),
        settle:     config.settle(),
    };
    let (reports, updates) = mpsc::channel();
    let (workers, first_reports): (Vec<_>, Vec<_>) = config
        .drives()
        .iter()
        .enumerate()
        .map(|(index, mount)| {
            DriveWorker::start(mount.clone(), DriveIndex(index), settings, reports.clone())
                .with_context(|| format!("start the worker for {}", mount.display()))
        })
        .collect::<anyhow::Result<Vec<_>>>()?
        .into_iter()
        .unzip();
    drop(reports);
    let listener = Arc::clone(&control);
    thread::Builder::new()
        .name("control".to_owned())
        .spawn(move || listener.answer_each(&workers))
        .context("start the control thread")?;
    Publisher::new(&config, host_name(), first_reports).run(&updates);
    Ok(())
}

/// The name of this computer.
fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}
