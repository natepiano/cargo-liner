use std::fmt;
use std::io;
use std::io::Stdout;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::Mutex;

use crossterm::Command;
use crossterm::event::DisableFocusChange;
use crossterm::event::DisableMouseCapture;
use crossterm::event::EnableFocusChange;
use crossterm::event::EnableMouseCapture;
use crossterm::event::KeyboardEnhancementFlags;
use crossterm::event::PopKeyboardEnhancementFlags;
use crossterm::event::PushKeyboardEnhancementFlags;
use crossterm::execute;
use crossterm::terminal::EnterAlternateScreen;
use crossterm::terminal::LeaveAlternateScreen;
use crossterm::terminal::disable_raw_mode;
use crossterm::terminal::enable_raw_mode;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use terminal_colorsaurus::QueryOptions;
use terminal_colorsaurus::ThemeMode;
use tui_pane::Appearance;
use tui_pane::PERF_LOG_TARGET;

use super::event_loop;
use super::tree_state;
use crate::config;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
use crate::constants::GNU_MALLOC_ARENA_LIMIT;
use crate::http::HttpClient;
use crate::project::AbsolutePath;
use crate::project::WorkspaceMetadataStore;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::scan::ExcludeDirs;
use crate::scan::MetadataRefreshQueue;
use crate::scan::StreamingScanStartup;
use crate::tui::app::App;
use crate::tui::constants::PERF_LOG_FILE;
use crate::tui::constants::PREVIOUS_PERF_LOG_FILE;
use crate::tui::settings;

/// The kitty keyboard protocol level cargo-port asks terminals for, wrapped so
/// that terminals without it are left alone rather than treated as failures.
///
/// crossterm's own [`PushKeyboardEnhancementFlags`] and
/// [`PopKeyboardEnhancementFlags`] return `io::ErrorKind::Unsupported` on
/// Windows — their `is_ansi_code_supported` is hardcoded `false`, so every
/// Windows console routes to a `execute_winapi` that only reports the error.
/// That aborts `setup_terminal` before the first frame. These variants emit the
/// same escape sequences through crossterm and do nothing on a console that
/// cannot accept them.
enum KeyboardEnhancement {
    Push(KeyboardEnhancementFlags),
    Pop,
}

impl Command for KeyboardEnhancement {
    fn write_ansi(&self, f: &mut impl fmt::Write) -> fmt::Result {
        match *self {
            Self::Push(keyboard_enhancement_flags) => {
                PushKeyboardEnhancementFlags(keyboard_enhancement_flags).write_ansi(f)
            },
            Self::Pop => PopKeyboardEnhancementFlags.write_ansi(f),
        }
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> io::Result<()> { Ok(()) }
}

fn setup_terminal() -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    // Legacy terminal input represents Space and Shift+Space with the same
    // byte. `REPORT_ALL_KEYS_AS_ESCAPE_CODES` makes crossterm receive them as
    // distinct CSI-u `KeyEvent`s. This also retains Shift on punctuation such
    // as `?`; `keymap::canonical_event_code_and_mods` converts that redundant
    // modifier back to the representation stored in keymap TOML. The Windows
    // console reports both distinctions natively, so nothing is lost there when
    // the sequence goes unanswered.
    execute!(
        stdout,
        EnterAlternateScreen,
        KeyboardEnhancement::Push(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
        )
    )?;
    enable_input_modes()?;
    let backend = CrosstermBackend::new(stdout);
    Terminal::new(backend)
}

/// Enable the input modes the TUI reads: mouse reporting and focus-change
/// reporting. Safe from startup and from the one-shot re-arm after the
/// first draw, neither of which runs in response to a focus event.
///
/// Never call this from the focus-gain handler — use
/// [`rearm_mouse_capture`] there, and see its note for why.
pub(super) fn enable_input_modes() -> io::Result<()> {
    execute!(io::stdout(), EnableMouseCapture, EnableFocusChange)
}

/// Re-enable mouse reporting after a focus gain, for terminals that drop
/// it while the window is unfocused.
///
/// Deliberately does **not** re-send `EnableFocusChange`. Ghostty answers
/// that sequence with a focus-in report, so re-arming focus reporting from
/// inside the focus-gain handler is self-sustaining: report → re-arm →
/// report, indefinitely. Every pass re-ran the synthetic click at
/// `last_mouse_pos()`, walking the project-list selection across the tree
/// as the pointer moved.
///
/// Nothing is lost by dropping it. Focus reporting can only be re-armed
/// here when a focus event has already arrived, which is proof it was
/// still armed — so this call could never recover a terminal that had
/// actually stopped reporting focus.
pub(super) fn rearm_mouse_capture() -> io::Result<()> { execute!(io::stdout(), EnableMouseCapture) }

/// Probe the terminal for its actual background appearance via an OSC 11
/// query. Returns `None` when the terminal doesn't answer —
/// `terminal-colorsaurus` fails fast for terminals that don't support the
/// query, so this doesn't block on the timeout in that case. Call this in
/// the window after raw mode is enabled but before the input thread
/// starts, so the query response isn't consumed by `crossterm::event::read`.
fn detect_terminal_appearance() -> Option<Appearance> {
    match terminal_colorsaurus::theme_mode(QueryOptions::default()) {
        Ok(ThemeMode::Dark) => Some(Appearance::Dark),
        Ok(ThemeMode::Light) => Some(Appearance::Light),
        Err(err) => {
            tracing::debug!(error = %err, "terminal background detection unavailable");
            None
        },
    }
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> io::Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        KeyboardEnhancement::Pop,
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableFocusChange
    )?;
    Ok(())
}

/// Install a panic hook that restores the terminal before it calls the original hook.
fn restore_terminal_on_panic() {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            KeyboardEnhancement::Pop,
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableFocusChange
        );
        original_hook(panic_info);
    }));
}

/// Report a fatal startup/teardown error to both the perf log and
/// stderr. The tracing subscriber writes to a temp file (see
/// [`tui_pane::init_perf_log`]), not the terminal, so a bare
/// `tracing::error!` exits silently from the user's point of view.
/// Echoing to stderr ensures the console shows *something* before the
/// process exits. Call only after the terminal has been restored to
/// the normal screen.
fn report_fatal(message: &str) {
    tracing::error!("{message}");
    eprintln!("cargo-port: {message}");
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(
    unsafe_code,
    reason = "GNU libc arena policy runs before worker threads"
)]
fn limit_allocator_arenas() {
    // SAFETY: `mallopt` takes integer arguments. `run` calls it before it starts worker threads.
    unsafe { libc::mallopt(libc::M_ARENA_MAX, GNU_MALLOC_ARENA_LIMIT) };
}

fn init_perf_log() -> PathBuf {
    let perf_log_path = std::env::temp_dir().join(PERF_LOG_FILE);
    let previous_perf_log_path = std::env::temp_dir().join(PREVIOUS_PERF_LOG_FILE);
    tui_pane::init_perf_log(&perf_log_path, &previous_perf_log_path);
    perf_log_path
}

pub fn run() -> ExitCode {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    limit_allocator_arenas();

    let startup_settings = match settings::load_cargo_port_settings_for_startup() {
        Ok(settings) => settings,
        Err(err) => {
            report_fatal(&err);
            return ExitCode::FAILURE;
        },
    };
    let cargo_port_config = startup_settings.cargo_port_config.clone();
    config::set_active_config(&cargo_port_config);
    let perf_log_path = init_perf_log();

    let Ok(rt) = tokio::runtime::Runtime::new() else {
        report_fatal("failed to create async runtime");
        return ExitCode::FAILURE;
    };
    let Some(http_client) = HttpClient::new(rt.handle().clone()) else {
        report_fatal("failed to create HTTP client");
        return ExitCode::FAILURE;
    };
    let scan_started_at = std::time::Instant::now();
    tracing::trace!(
        target: PERF_LOG_TARGET,
        kind = "initial",
        run = 1,
        "scan_start"
    );
    let scan_dirs = scan::resolve_include_dirs(&cargo_port_config.tui.include_dirs);
    let metadata_store = Arc::new(Mutex::new(WorkspaceMetadataStore::new()));
    let metadata_refreshes = MetadataRefreshQueue::default();
    let source_measurements = Arc::new(crate::scan::SourceMeasurements::default());
    let (background_tx, background_rx) = scan::spawn_streaming_scan(StreamingScanStartup {
        scan_dirs,
        inline_dirs: &cargo_port_config.tui.inline_dirs,
        non_rust: cargo_port_config.tui.include_non_rust,
        exclude_dirs: ExcludeDirs::from(cargo_port_config.tui.exclude_dirs.as_slice()),
        client: http_client.clone(),
        metadata_store: Arc::clone(&metadata_store),
        metadata_refreshes: metadata_refreshes.clone(),
        source_measurements: Arc::clone(&source_measurements),
    });
    let appearance_tx = background_tx.clone();
    tui_pane::spawn_appearance_poller(rt.handle(), move |appearance| {
        let _ = appearance_tx.send(BackgroundMsg::AppearanceChanged(appearance));
    });

    restore_terminal_on_panic();

    let mut terminal = match setup_terminal() {
        Ok(t) => t,
        Err(e) => {
            report_fatal(&format!("failed to initialize terminal: {e}"));
            return ExitCode::FAILURE;
        },
    };

    let mut app = match App::new(
        &[],
        background_tx,
        background_rx,
        startup_settings,
        crate::tui::startup_services::StartupEnvironment::production(
            http_client,
            scan_started_at,
            metadata_store,
            metadata_refreshes,
            source_measurements,
        ),
        tui_pane::ColorMode::from_environment(),
    ) {
        Ok(app) => app,
        Err(e) => {
            let _ = restore_terminal(&mut terminal);
            report_fatal(&format!("failed to initialize app: {e:#}"));
            return ExitCode::FAILURE;
        },
    };
    tracing::info!(perf_log = %perf_log_path.display(), "tui_ready");
    // Call `detect_terminal_appearance` before `event_loop::spawn_input_thread` starts reading
    // input, so it cannot consume the OSC 11 response.
    app.set_terminal_appearance(detect_terminal_appearance());
    let input_rx = event_loop::spawn_input_thread();

    let result = event_loop::event_loop(&mut terminal, &mut app, &input_rx);

    // `tree_state::save_tree_state` persists selection and expansions on exit, including restart,
    // so the relaunched process restores the same state.
    tree_state::save_tree_state(&app);

    let should_restart = app.framework.restart_requested();
    let _ = restore_terminal(&mut terminal);

    if should_restart {
        restart_self();
    }

    let status = match result {
        Ok(()) => 0,
        Err(e) => {
            report_fatal(&format!("{e}"));
            1
        },
    };
    std::process::exit(status);
}

/// Replace the current process with a fresh instance of the same binary.
fn restart_self() {
    let executable_absolute_path = AbsolutePath::from(
        std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("cargo-port")),
    );
    let args: Vec<String> = std::env::args().skip(1).collect();

    #[cfg(unix)]
    {
        let err = std::process::Command::new(executable_absolute_path.as_path())
            .args(&args)
            .exec();
        tracing::error!("Failed to restart: {err}");
    }

    #[cfg(windows)]
    {
        match std::process::Command::new(executable_absolute_path.as_path())
            .args(&args)
            .spawn()
        {
            Ok(_) => std::process::exit(0),
            Err(err) => tracing::error!("Failed to restart: {err}"),
        }
    }
}
