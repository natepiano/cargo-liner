use tui_pane::CpuMonitor;
use tui_pane::CpuUsage;

use crate::channel;
use crate::channel::Receiver;
use crate::config::CpuConfig;
use crate::tui::startup_services::StartupEffect;
use crate::tui::startup_services::StartupServices;

/// Whether CPU monitoring has produced a real sample for this pane.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CpuSamplePhase {
    AwaitingFirstSample {
        core_count: usize,
    },
    Sampled(CpuUsage),
    Suppressed,
    /// The monitor worker could not be started.
    Unavailable,
}

impl CpuSamplePhase {
    pub(super) const fn core_count(&self) -> usize {
        match self {
            Self::AwaitingFirstSample { core_count } => *core_count,
            Self::Sampled(usage) => usage.cores.len(),
            Self::Suppressed | Self::Unavailable => 0,
        }
    }
}

pub(super) enum CpuMonitorSlot {
    Active(CpuMonitor),
    Inert(Receiver<CpuUsage>),
}

impl CpuMonitorSlot {
    pub(super) fn new(cpu_config: &CpuConfig, startup_services: &StartupServices) -> Self {
        let startup_effect = startup_services.cpu_monitor_effect();
        startup_services.record_cpu_monitor(startup_effect);
        match startup_effect {
            StartupEffect::Real => Self::Active(CpuMonitor::new(cpu_config.poll_ms)),
            StartupEffect::Suppressed => {
                let (_sample_tx, samples) = channel::unbounded();
                Self::Inert(samples)
            },
        }
    }

    pub(super) fn latest(&self) -> Option<CpuUsage> {
        match self {
            Self::Active(monitor) => monitor.latest(),
            Self::Inert(samples) => samples.try_iter().last(),
        }
    }

    pub(super) const fn initial_sample_phase(&self) -> CpuSamplePhase {
        match self {
            Self::Active(monitor) if monitor.is_sampling() => CpuSamplePhase::AwaitingFirstSample {
                core_count: monitor.core_count(),
            },
            Self::Active(_) => CpuSamplePhase::Unavailable,
            Self::Inert(_) => CpuSamplePhase::Suppressed,
        }
    }

    pub(super) const fn receiver(&self) -> &Receiver<CpuUsage> {
        match self {
            Self::Active(monitor) => monitor.receiver(),
            Self::Inert(samples) => samples,
        }
    }

    pub(super) const fn is_sampling(&self) -> bool {
        match self {
            Self::Active(monitor) => monitor.is_sampling(),
            Self::Inert(_) => false,
        }
    }
}
