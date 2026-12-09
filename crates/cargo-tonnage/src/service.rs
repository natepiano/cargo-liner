//! Starts the drive workers, the control socket and the sizes publisher.

use std::path::Path;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::mpsc;
use std::thread;

use anyhow::Context;

use crate::config::Config;
use crate::control::ControlSocket;
use crate::drive::DriveWorker;
use crate::drive::WorkerSettings;
use crate::follow::FilesystemWatches;
use crate::output::DriveIndex;
use crate::output::Publisher;
use crate::roots::RootLayout;

/// Start the drive and control threads. Write the sizes file on this thread.
pub(crate) fn serve(config_path: &Path) -> anyhow::Result<()> {
    serve_with_control(config_path, |_| Ok(()))
}

pub(crate) fn serve_with_control(
    config_path: &Path,
    bound: impl FnOnce(&ControlSocket) -> std::io::Result<()>,
) -> anyhow::Result<()> {
    let config = Config::read(config_path).context("read settings for serve")?;
    let control = Arc::new(ControlSocket::bind(config.runtime_directory())?);
    bound(&control)?;
    let settings = WorkerSettings {
        measure_limits: config.measure_limits(),
        settle:         config.settle(),
    };
    let (reports, updates) = mpsc::channel();
    let layout = Arc::new(RwLock::new(RootLayout::read(config.roots())?));
    let watches = FilesystemWatches::default();
    let mut workers = Vec::new();
    let mut first_reports = Vec::new();
    let mut threads = Vec::new();
    for (index, root) in config.roots().iter().enumerate() {
        let excluded = layout
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .exclusions(index);
        let started = DriveWorker::start(
            root,
            DriveIndex(index),
            settings,
            reports.clone(),
            watches.clone(),
            excluded,
        )
        .with_context(|| format!("start the worker for {}", root.path.display()))?;
        workers.push(started.worker);
        first_reports.push(started.first);
        threads.push(started.thread);
    }
    drop(reports);
    let roots = config.roots().to_vec();
    let routing = Arc::clone(&layout);
    let socket = Arc::clone(&control);
    let listener = thread::Builder::new()
        .name("control".to_owned())
        .spawn(move || socket.answer_each(&workers, &roots, &routing))
        .context("start the control thread")?;
    Publisher::new(&config, host_name(), first_reports, layout).run(&updates);
    control.stop();
    listener
        .join()
        .map_err(|_| anyhow::anyhow!("the control thread panicked"))?;
    for thread in threads {
        thread
            .join()
            .map_err(|_| anyhow::anyhow!("a drive worker panicked"))?;
    }
    Ok(())
}

/// The name of this computer.
fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}
