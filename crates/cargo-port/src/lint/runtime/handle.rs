use std::time::SystemTime;

#[derive(Clone, Copy)]
pub enum StartupLintRequestTime {
    AtRequest,
    SourceChangedAt(SystemTime),
}
