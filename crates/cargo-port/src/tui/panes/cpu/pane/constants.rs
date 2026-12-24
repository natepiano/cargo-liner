pub(super) const CPU_AWAITING_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ CPU cores    16 │|
|│ Sampling…       │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|└─────────────────┘|
";

pub(super) const CPU_SAMPLED_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ CPU cores     8 │|
|│ Total       37% │|
|│ 1 ███       42% │|
|│ 2 █         17% │|
|│ 3 ███████   88% │|
|│ 4            0% │|
|│ 5 ████████ 100% │|
|│ 6 █          1% │|
|├─────────────────┤|
|│ System      12% │|
|│ User        25% │|
|│ Idle        63% │|
|├─────────────────┤|
|│ GPU unavailable │|
|└────1 of 2 ▼─────┘|
";

#[cfg(target_os = "macos")]
pub(super) const CPU_PARTIAL_GPU_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ CPU cores     1 │|
|│ Total       37% │|
|│ 1 ███       42% │|
|│                 │|
|│                 │|
|├─────────────────┤|
|│ System      12% │|
|│ User        25% │|
|│ Idle        63% │|
|├─────────────────┤|
|│ GPU cores     – │|
|│ Device      73% │|
|│ Renderer      – │|
|│ Tiler         – │|
|└─────────────────┘|
";

pub(super) const CPU_SUPPRESSED_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ Monitoring off  │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|└─────────────────┘|
";

pub(super) const CPU_UNAVAILABLE_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ Unavailable     │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|└─────────────────┘|
";
