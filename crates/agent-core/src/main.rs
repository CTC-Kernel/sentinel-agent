// Copyright (c) 2024-2026 Cyber Threat Consulting
// SPDX-License-Identifier: MIT

#![windows_subsystem = "windows"]
//! Sentinel GRC Agent - Main entry point.
//!
//! This binary can run in multiple modes:
//! - Foreground: `sentinel-agent` or `sentinel-agent run` (with tray icon)
//! - Headless: `sentinel-agent run --no-tray` (for servers)
//! - Service: `sentinel-agent --service` (called by SCM/systemd)
//! - Install: `sentinel-agent install` (requires admin/root)
//! - Uninstall: `sentinel-agent uninstall` (requires admin/root)

#[cfg(feature = "gui")]
mod gui_commands;

use agent_common::config::AgentConfig;
#[cfg(feature = "tray")]
use agent_core::tray;
use agent_core::{AgentRuntime, init_logging, service};
use clap::{Parser, Subcommand};
#[cfg(feature = "tray")]
use muda::MenuEvent;
use std::process::ExitCode;
#[cfg(feature = "tray")]
use std::sync::atomic::Ordering;
#[cfg(feature = "tray")]
use tao::event_loop::{ControlFlow, EventLoopBuilder};
#[cfg(any(feature = "gui", feature = "tray"))]
use tracing::debug;
use tracing::{error, info, warn};

#[derive(Parser)]
#[command(name = "sentinel-agent")]
#[command(author = "Sentinel GRC")]
#[command(version)]
#[command(about = "Endpoint compliance monitoring agent for Sentinel GRC", long_about = None)]
struct Cli {
    /// Run as a Windows Service (internal use)
    #[arg(long, hide = true)]
    service: bool,

    /// Started again with administrator rights after asking for them
    /// (Windows desktop app, internal use)
    #[arg(long, hide = true)]
    elevated_relaunch: bool,

    /// Configuration file path
    #[arg(short, long)]
    config: Option<String>,

    /// Log level (trace, debug, info, warn, error)
    #[arg(short, long, default_value = "info")]
    log_level: String,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Enroll the agent with an enrollment token
    Enroll {
        /// The enrollment token from the Sentinel GRC dashboard.
        ///
        /// Passing the token on the command line exposes it to other local
        /// users via the process list; prefer the SENTINEL_ENROLLMENT_TOKEN
        /// environment variable or the interactive prompt (omit this flag).
        /// On Windows, the token given to the installer is used when none is
        /// passed.
        #[arg(short, long, env = "SENTINEL_ENROLLMENT_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Server URL (overrides config file)
        #[arg(short, long)]
        server: Option<String>,
    },
    /// Run without a platform: local protection only (EDR, integrity,
    /// compliance, scanning), no enrollment, no upload, no remote command.
    Standalone {
        /// Leave standalone mode; enroll afterwards with `enroll --token`.
        #[arg(long)]
        disable: bool,
    },
    /// Install the agent as a system service
    Install,
    /// Uninstall the agent service
    Uninstall {
        /// Remove all data including config, logs, and database
        #[arg(long)]
        purge: bool,

        /// Keep log files even with --purge
        #[arg(long)]
        keep_logs: bool,
    },
    /// Start the agent service
    Start,
    /// Stop the agent service
    Stop,
    /// Show the agent service status
    Status,
    /// Print the inventory of this system (system and hardware, accounts,
    /// groups, services, listening ports, Windows updates, containers) as
    /// JSON
    Inventory,
    /// Run the privileged helper (root): executes the firewall and isolation
    /// actions requested by the desktop app, which runs as the user.
    PrivilegedHelper,
    /// Restrict the data directory to SYSTEM and Administrators (Windows,
    /// run by the installer)
    #[command(hide = true)]
    SecureDataDir,
    /// Run in foreground mode
    Run {
        /// Run without system tray icon (headless mode for servers)
        #[arg(long)]
        no_tray: bool,
    },
}

fn main() -> ExitCode {
    // systemd's notification socket stays with the agent, not its commands.
    // SAFETY: first statement of main, the process is still single-threaded.
    unsafe { service::watchdog::take_environment() };
    // Local AI: one compute thread per physical core, before any thread starts.
    #[cfg(feature = "llm")]
    // SAFETY: first statement of main, the process is still single-threaded.
    unsafe {
        agent_llm::hardware::configure_threads()
    };
    // Windows: write a startup breadcrumb before anything else so silent crashes
    // leave a trace in C:\ProgramData\Sentinel\logs\startup.log.
    #[cfg(windows)]
    {
        // Even though we are a "windows" subsystem (so double-clicking doesn't spawn a console),
        // we still want printf/println to work if launched from an existing cmd/powershell.
        unsafe {
            let _ = windows::Win32::System::Console::AttachConsole(
                windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }

        use std::fs::{self, OpenOptions};
        use std::io::Write;
        let log_dir = r"C:\ProgramData\Sentinel\logs";
        let log_file = r"C:\ProgramData\Sentinel\logs\startup.log";
        let _ = fs::create_dir_all(log_dir);

        // Prevent infinite growth by keeping it under 5MB
        if let Ok(metadata) = fs::metadata(log_file)
            && metadata.len() > 5 * 1024 * 1024
        {
            let _ = fs::rename(log_file, format!("{}.old", log_file));
        }

        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_file) {
            let _ = writeln!(
                f,
                "[{}] starting, args: {:?}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                redact_token(std::env::args())
            );
        }
    }

    // Install a panic hook early so panics are always logged to stderr and
    // never silently swallowed (e.g. in background threads).
    std::panic::set_hook(Box::new(|panic_info| {
        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic".to_string()
        };
        let location = panic_info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());

        let msg = format!("PANIC at {}: {}", location, payload);
        eprintln!("{}", msg);

        // Also log to a file on Windows so we can see it even if stderr is hidden
        #[cfg(windows)]
        {
            use std::fs::{self, OpenOptions};
            use std::io::Write;
            let log_dir = r"C:\ProgramData\Sentinel\logs";
            let panic_log = r"C:\ProgramData\Sentinel\logs\panic.log";
            let _ = fs::create_dir_all(log_dir);

            // Prevent infinite growth
            if let Ok(metadata) = fs::metadata(panic_log)
                && metadata.len() > 5 * 1024 * 1024
            {
                let _ = fs::rename(panic_log, format!("{}.old", panic_log));
            }

            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(panic_log) {
                let _ = writeln!(
                    f,
                    "[{}] {}",
                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                    msg
                );
            }
        }

        // Let the natural unwind complete so destructors run (DB WAL merge, key zeroize).
        // Do NOT call std::process::exit() here as it skips all destructors.
    }));

    let cli = Cli::parse();

    // Handle --service flag (called by SCM/systemd)
    if cli.service {
        return run_as_service();
    }

    // A relaunched instance lets the one that spawned it finish first, so
    // the single-instance guard, the database and the log files are free.
    wait_for_relaunch_parent();

    // Determine if we'll launch the GUI (feature enabled + not headless).
    // GUI mode defers logging init to use the terminal-aware tracing subscriber.
    #[cfg(feature = "gui")]
    let gui_mode = match &cli.command {
        Some(Commands::Run { no_tray }) => !no_tray,
        None => true, // default mode = run with tray/GUI
        _ => false,   // enroll, install, etc. don't use GUI
    };
    #[cfg(not(feature = "gui"))]
    let gui_mode = false;

    // Windows: the agent's configuration, rules and database belong to the
    // administrators alone, so the desktop app runs elevated. Started
    // without, it asks Windows for it.
    #[cfg(all(windows, feature = "gui"))]
    if gui_mode && !service::is_admin() {
        return relaunch_elevated(cli.elevated_relaunch);
    }

    // Initialize logging immediately to capture setup errors.
    // In GUI mode, logging is deferred to run_with_gui() which installs
    // the tracing subscriber with the GUI terminal bridge and connects
    // the event sender.  Initializing here would install a subscriber
    // whose bridge is never connected, and the second init in
    // run_with_gui() would silently fail (global subscriber already set).
    if !gui_mode {
        init_logging(&cli.log_level);
    }

    // A command run as root (enroll, standalone, status, inventory…) may
    // create files in the agent's directories: what it creates, and the
    // service's own files (database, key, configuration — which repairs a
    // database an earlier root run left behind), go back to the account
    // that owns those directories, the service's.
    #[cfg(unix)]
    let hands_files_back = matches!(
        cli.command,
        Some(
            Commands::Enroll { .. }
                | Commands::Standalone { .. }
                | Commands::Install
                | Commands::Start
                | Commands::Stop
                | Commands::Status
                | Commands::Inventory
        )
    );
    #[cfg(unix)]
    if hands_files_back {
        service::data_dir::remember_root_owned_entries();
    }
    let code = run_command(cli);
    #[cfg(unix)]
    if hands_files_back {
        service::data_dir::hand_agent_files_to_their_owner();
    }
    code
}

/// Run the subcommand of the command line (the agent itself without one).
fn run_command(cli: Cli) -> ExitCode {
    // Handle subcommands
    match cli.command {
        Some(Commands::Enroll { token, server }) => {
            let token = match token
                .or_else(AgentConfig::installer_enrollment_token)
                .or_else(prompt_enrollment_token)
            {
                Some(t) => t,
                None => {
                    error!(
                        "No enrollment token provided. Pass --token, set \
                         SENTINEL_ENROLLMENT_TOKEN, or enter it at the prompt."
                    );
                    return ExitCode::FAILURE;
                }
            };
            handle_enroll(&token, server.as_deref())
        }
        Some(Commands::Standalone { disable }) => handle_standalone(disable),
        Some(Commands::Install) => handle_install(),
        Some(Commands::Uninstall { purge, keep_logs }) => handle_uninstall(purge, keep_logs),
        Some(Commands::Start) => handle_start(),
        Some(Commands::Stop) => handle_stop(),
        Some(Commands::Status) => handle_status(),
        Some(Commands::Inventory) => handle_inventory(),
        Some(Commands::PrivilegedHelper) => handle_privileged_helper(&cli.log_level),
        Some(Commands::SecureDataDir) => handle_secure_data_dir(),
        Some(Commands::Run { no_tray }) => handle_run(cli.config, no_tray, &cli.log_level),
        None => handle_run(cli.config, false, &cli.log_level),
    }
}

/// Whether `SENTINEL_STANDALONE` in the environment pins the agent to
/// standalone mode whatever the configuration file says.
fn standalone_forced_by_env() -> bool {
    std::env::var("SENTINEL_STANDALONE").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Environment variable carrying the PID of the instance a relaunch
/// replaces; the new instance waits for it to exit before starting.
const RELAUNCH_PARENT_ENV: &str = "SENTINEL_RELAUNCH_AFTER_PID";

/// Start a fresh copy of this executable with the same arguments, detached,
/// so it outlives the current process. The copy waits for this PID to exit
/// (see [`wait_for_relaunch_parent`]) before it takes over.
#[cfg(feature = "gui")]
fn spawn_relaunch() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut command = std::process::Command::new(&exe);
    command
        .args(&args)
        .env(RELAUNCH_PARENT_ENV, std::process::id().to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: closing this one's terminal or session
        // must not take the relaunched agent with it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }
    let child = command.spawn()?;
    info!(
        "Relaunched {} as pid {}; this instance shuts down",
        exe.display(),
        child.id()
    );
    Ok(())
}

/// If this process was started by [`spawn_relaunch`], wait (bounded) for the
/// instance it replaces to exit. A no-op otherwise.
fn wait_for_relaunch_parent() {
    let Some(pid) = std::env::var(RELAUNCH_PARENT_ENV)
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
    else {
        return;
    };
    if pid == std::process::id() {
        return;
    }
    if wait_for_pid_exit(pid, std::time::Duration::from_secs(30)) {
        // The previous instance released its handles a moment ago; give
        // the OS time to close the window and free the instance guard.
        std::thread::sleep(std::time::Duration::from_millis(300));
    } else {
        warn!(
            "Previous agent instance (pid {}) is still running after 30s; starting anyway",
            pid
        );
    }
}

/// Poll until `pid` is gone or `timeout` elapses. Returns whether it exited.
fn wait_for_pid_exit(pid: u32, timeout: std::time::Duration) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    let deadline = std::time::Instant::now() + timeout;
    let mut system = sysinfo::System::new();
    loop {
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        // A zombie has exited: only its parent's `wait` is missing, and
        // that parent is not us.
        let exited = system.process(pid).is_none_or(|process| {
            matches!(
                process.status(),
                sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead
            )
        });
        if exited {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Start this executable again through the Windows elevation prompt, with
/// the same arguments, and let this instance end. When that was already
/// tried, the prompt was declined, or the account is not an administrator,
/// say why the app cannot open.
#[cfg(all(windows, feature = "gui"))]
fn relaunch_elevated(already_relaunched: bool) -> ExitCode {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};

    if !already_relaunched && let Ok(exe) = std::env::current_exe() {
        let parameters = std::iter::once("--elevated-relaunch".to_string())
            .chain(std::env::args().skip(1).map(|arg| quote_argument(&arg)))
            .collect::<Vec<_>>()
            .join(" ");
        // SAFETY: every string is a NUL-terminated HSTRING alive for the call.
        let started = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                &HSTRING::from(exe.as_os_str()),
                &HSTRING::from(parameters),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // Above 32: started; otherwise declined or failed.
        if started.0 as usize > 32 {
            return ExitCode::SUCCESS;
        }
    }
    warn!("The desktop app needs administrator rights and did not get them");
    show_fatal_error(
        "Sentinel Agent s'ouvre avec les droits d'administrateur : sa configuration, \
         ses règles et sa base de données sont réservées aux administrateurs de ce poste.\n\n\
         Ouvrez-le avec un compte administrateur et acceptez la demande d'élévation.",
    );
    ExitCode::FAILURE
}

/// `arg` as one argument of a Windows command line (the rules of the
/// Microsoft C runtime, which Rust programs follow too).
#[cfg(all(windows, feature = "gui"))]
fn quote_argument(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(c);
                backslashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

/// The command line as the startup log keeps it: an enrollment token given
/// with `--token` / `-t` is masked.
#[cfg(any(windows, test))]
fn redact_token(args: impl Iterator<Item = String>) -> Vec<String> {
    const MASK: &str = "[REDACTED]";
    let mut mask_next = false;
    args.map(|arg| {
        if std::mem::take(&mut mask_next) {
            MASK.to_string()
        } else if arg == "--token" || arg == "-t" {
            mask_next = true;
            arg
        } else if arg.starts_with("--token=") {
            format!("--token={MASK}")
        } else if arg.starts_with("-t") && arg.len() > 2 && !arg.starts_with("--") {
            format!("-t{MASK}")
        } else {
            arg
        }
    })
    .collect()
}

/// Restrict the data directory to SYSTEM and Administrators: run by the
/// Windows installer, which cannot rely on the service to have started.
fn handle_secure_data_dir() -> ExitCode {
    #[cfg(windows)]
    {
        match service::secure_data_directory() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                error!("{}", e);
                ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(windows))]
    {
        error!("secure-data-dir only applies to Windows");
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod redact_tests {
    use super::redact_token;

    fn redacted(args: &[&str]) -> Vec<String> {
        redact_token(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn the_enrollment_token_never_reaches_the_startup_log() {
        assert_eq!(
            redacted(&[
                "agent",
                "enroll",
                "--token",
                "secret",
                "--server",
                "https://x"
            ]),
            [
                "agent",
                "enroll",
                "--token",
                "[REDACTED]",
                "--server",
                "https://x"
            ]
        );
        assert_eq!(
            redacted(&["agent", "enroll", "-t", "secret"]),
            ["agent", "enroll", "-t", "[REDACTED]"]
        );
        assert_eq!(
            redacted(&["agent", "enroll", "--token=secret"]),
            ["agent", "enroll", "--token=[REDACTED]"]
        );
        assert_eq!(
            redacted(&["agent", "enroll", "-tsecret"]),
            ["agent", "enroll", "-t[REDACTED]"]
        );
        assert_eq!(
            redacted(&["agent", "run", "--no-tray"]),
            ["agent", "run", "--no-tray"]
        );
    }
}

#[cfg(all(test, windows, feature = "gui"))]
mod quote_tests {
    use super::quote_argument;

    #[test]
    fn arguments_survive_the_elevated_relaunch() {
        assert_eq!(quote_argument("run"), "run");
        assert_eq!(quote_argument(""), "\"\"");
        assert_eq!(
            quote_argument(r"C:\Program Files\x"),
            r#""C:\Program Files\x""#
        );
        assert_eq!(quote_argument(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_argument(r"dir with space\"), r#""dir with space\\""#);
    }
}

#[cfg(test)]
mod relaunch_tests {
    use super::wait_for_pid_exit;
    use std::time::Duration;

    #[test]
    fn waiting_on_a_live_process_times_out() {
        assert!(
            !wait_for_pid_exit(std::process::id(), Duration::from_millis(300)),
            "this very process cannot have exited"
        );
    }

    #[test]
    fn waiting_on_an_exiting_process_returns_once_it_is_gone() {
        let mut child =
            agent_common::process::silent_command(if cfg!(windows) { "cmd" } else { "sh" })
                .args(if cfg!(windows) {
                    ["/C", "exit 0"]
                } else {
                    ["-c", "sleep 0.2"]
                })
                .spawn()
                .expect("spawn a short-lived child");
        let pid = child.id();
        assert!(wait_for_pid_exit(pid, Duration::from_secs(10)));
        let _ = child.wait();
    }
}

/// Switch the agent into (or out of) standalone mode by writing the
/// platform configuration file; the service picks it up at its next start.
fn handle_standalone(disable: bool) -> ExitCode {
    // Cutting an endpoint off its platform (or reconnecting it) is an
    // administrator's decision: a standard user must not be able to silence
    // the reporting from a shell.
    if !agent_core::service::is_admin() {
        error!(
            "Changing the standalone mode requires administrator (root) privileges. \
             Re-run this command elevated."
        );
        return ExitCode::FAILURE;
    }
    match AgentConfig::persist_standalone(!disable) {
        Ok(path) if disable => {
            info!(
                "Standalone mode disabled in {}. Enroll with: sentinel-agent enroll --token <TOKEN>",
                path.display()
            );
            if standalone_forced_by_env() {
                warn!(
                    "SENTINEL_STANDALONE is set in the environment and overrides the file: \
                     unset it (service unit, launchd plist, or system variables) too"
                );
            }
            ExitCode::SUCCESS
        }
        Ok(path) => {
            info!(
                "Standalone mode enabled in {}: no platform, local protection only. \
                 Restart the agent to apply.",
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("Could not update the configuration file: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// Interactively prompt for the enrollment token on stdin.
///
/// Used when neither `--token` nor `SENTINEL_ENROLLMENT_TOKEN` is provided,
/// so the token never appears in the process list or shell history. Returns
/// `None` on empty input or when stdin is not a terminal (e.g. scripted runs).
fn prompt_enrollment_token() -> Option<String> {
    use std::io::{BufRead, IsTerminal, Write};

    if !std::io::stdin().is_terminal() {
        return None;
    }

    eprint!("Enrollment token: ");
    let _ = std::io::stderr().flush();

    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    let token = line.trim().to_string();
    if token.is_empty() { None } else { Some(token) }
}

/// Enroll the agent with a token.
fn handle_enroll(token: &str, server_url: Option<&str>) -> ExitCode {
    use agent_storage::{Database, DatabaseConfig, KeyManager};
    use agent_sync::EnrollmentManager;

    info!("Enrolling Sentinel Agent...");

    // Create runtime for async operations
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            error!("Failed to create runtime: {}", e);
            return ExitCode::FAILURE;
        }
    };

    // Load config with the enrollment token
    let mut config = match AgentConfig::load(None) {
        Ok(config) => config,
        Err(e) => {
            // Use default config if none exists
            warn!("No config found, using defaults: {}", e);
            AgentConfig::default()
        }
    };
    config.enrollment_token = Some(token.to_string());
    if let Some(url) = server_url {
        config.server_url = url.to_string();
    }

    // Initialize database (with recovery for encryption mismatches since enrollment
    // is always done on a non-enrolled agent)
    let db_config = DatabaseConfig::default();
    let key_manager = match KeyManager::new() {
        Ok(km) => km,
        Err(e) => {
            if let agent_storage::StorageError::EncryptionLost(_) = &e {
                warn!(
                    "Encryption context lost during enrollment. Resetting to recover: {}",
                    e
                );
                let db_path = std::path::PathBuf::from(&config.db_path);
                #[cfg(windows)]
                let key_file = "key.dpapi";
                #[cfg(not(windows))]
                let key_file = ".sentinel-key";
                let key_path = db_path
                    .parent()
                    .map(|p| p.join(key_file))
                    .unwrap_or_else(|| std::path::PathBuf::from(key_file));

                let _ = std::fs::remove_file(&db_path);
                if let Err(re) = std::fs::remove_file(&key_path) {
                    warn!("Failed to remove old key file: {}", re);
                }
                match KeyManager::new() {
                    Ok(km) => km,
                    Err(retry_err) => {
                        error!("Failed to recover key manager: {}", retry_err);
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                error!("Failed to initialize key manager: {}", e);
                return ExitCode::FAILURE;
            }
        }
    };

    let db = match Database::open(db_config.clone(), &key_manager) {
        Ok(db) => db,
        Err(e) => {
            if matches!(&e, agent_storage::StorageError::Encryption(_)) {
                warn!(
                    "Database encryption mismatch during enrollment: {}. Resetting.",
                    e
                );
                let db_path = std::path::PathBuf::from(&config.db_path);
                #[cfg(windows)]
                let key_file = "key.dpapi";
                #[cfg(not(windows))]
                let key_file = ".sentinel-key";
                let key_path = db_path
                    .parent()
                    .map(|p| p.join(key_file))
                    .unwrap_or_else(|| std::path::PathBuf::from(key_file));

                if db_path.exists() {
                    let backup_path = db_path.with_extension("db.bak");
                    if let Err(re) = std::fs::rename(&db_path, &backup_path) {
                        warn!("Failed to backup database: {}", re);
                        let _ = std::fs::remove_file(&db_path);
                    } else {
                        info!("Backed up old database to {:?}", backup_path);
                    }
                }
                if let Err(re) = std::fs::remove_file(&key_path) {
                    warn!("Failed to remove old key file: {}", re);
                }

                let key_manager = match KeyManager::new() {
                    Ok(km) => km,
                    Err(retry_err) => {
                        error!("Failed to recover key manager after reset: {}", retry_err);
                        return ExitCode::FAILURE;
                    }
                };
                match Database::open(db_config, &key_manager) {
                    Ok(db) => {
                        info!("Database recreated successfully for enrollment");
                        db
                    }
                    Err(retry_err) => {
                        error!("Failed to open database after reset: {}", retry_err);
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                error!("Failed to open database: {}", e);
                return ExitCode::FAILURE;
            }
        }
    };

    // Perform enrollment
    let enrollment_manager = EnrollmentManager::new(&config, &db);

    match rt.block_on(enrollment_manager.ensure_enrolled()) {
        Ok(credentials) => {
            info!(
                "Enrollment successful! Agent ID: {}, Organization: {}",
                credentials.agent_id, credentials.organization_id
            );
            // Persist the server URL so the service started afterwards talks to
            // the same platform (on-premise instances rely on this; otherwise the
            // service would fall back to the compiled-in SaaS default).
            if let Some(url) = server_url {
                match AgentConfig::persist_server_url(url) {
                    Ok(path) => info!("Server URL saved to {}", path.display()),
                    Err(e) => warn!(
                        "Enrolled, but the server URL could not be saved to the config file: {}. \
                         Set \"server_url\" manually in agent.json before starting the service.",
                        e
                    ),
                }
            }
            // Private CA given at enrollment (SENTINEL_CA_CERT_PATH): the service
            // started afterwards must trust the same certificate, otherwise every
            // call to an on-premise platform with a self-signed certificate fails
            // with UnknownIssuer.
            if let Some(ref ca_path) = config.ca_cert_path {
                match AgentConfig::persist_value_to(
                    &AgentConfig::platform_config_path(),
                    "ca_cert_path",
                    serde_json::Value::String(ca_path.clone()),
                ) {
                    Ok(()) => info!(
                        "CA certificate path saved to the configuration: {}",
                        ca_path
                    ),
                    Err(e) => warn!(
                        "Enrolled, but the CA certificate path could not be saved: {}. \
                         Set \"ca_cert_path\" manually in agent.json before starting the service.",
                        e
                    ),
                }
            }
            // An enrolled agent is a connected one: leave standalone mode.
            if config.standalone {
                match AgentConfig::persist_standalone(false) {
                    Ok(path) => info!("Standalone mode disabled in {}", path.display()),
                    Err(e) => warn!(
                        "Enrolled, but standalone mode could not be cleared in the config file: {}. \
                         Set \"standalone\": false in agent.json before starting the service.",
                        e
                    ),
                }
            }
            // `sudo enroll` right after the installation creates the database
            // as root, before the service did: hand it to the service's
            // account, or every write of the service fails.
            #[cfg(unix)]
            service::data_dir::hand_agent_files_to_their_owner();
            // The packages start the service before the enrollment; it waits
            // for it. Restart it now so that it runs with the identity and
            // the configuration just written.
            match service::restart_after_enrollment() {
                Ok(true) => info!("Service restarted: the agent now runs enrolled"),
                Ok(false) => info!("You can now start the agent with: sentinel-agent"),
                Err(e) => warn!(
                    "Enrolled, but the service could not be restarted ({}). The service \
                     picks the enrollment up by itself within a minute, or restart it \
                     (systemctl restart sentinel-agent).",
                    e
                ),
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!(
                "Enrollment failed: {}. Please check: the token is valid and not expired, you have network connectivity, the token hasn't reached its usage limit",
                e
            );
            ExitCode::FAILURE
        }
    }
}

/// Run as a system service (Windows SCM or systemd).
fn run_as_service() -> ExitCode {
    // Initialize logging to file for service mode
    init_logging("info");

    // The desktop interface is this service's companion: serve it.
    #[cfg(all(windows, feature = "gui"))]
    service::set_runtime_hook(Box::new(attach_service_channel));

    match service::run_as_service() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("Service error: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// Install the service.
fn handle_install() -> ExitCode {
    let executable = match std::env::current_exe() {
        Ok(path) => path.to_string_lossy().to_string(),
        Err(e) => {
            error!("Failed to get executable path: {}", e);
            return ExitCode::FAILURE;
        }
    };

    match service::install_service(&executable) {
        Ok(()) => {
            info!(
                "Service installed successfully. Use 'sentinel-agent start' to start the service."
            );
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::AlreadyInstalled) => {
            info!("Service is already installed.");
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::PermissionDenied(msg)) => {
            error!("Permission denied: {}. Run as Administrator/root.", msg);
            ExitCode::FAILURE
        }
        Err(e) => {
            error!("Failed to install service: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// Uninstall the service.
fn handle_uninstall(purge: bool, keep_logs: bool) -> ExitCode {
    use agent_core::cleanup::{CleanupOptions, cleanup_data, print_cleanup_summary};

    // First, uninstall the service
    match service::uninstall_service() {
        Ok(()) => {
            info!("Service uninstalled successfully");
        }
        Err(service::ServiceError::NotInstalled) => {
            info!("Service is not installed.");
        }
        Err(service::ServiceError::PermissionDenied(msg)) => {
            error!("Permission denied: {}. Run as Administrator/root.", msg);
            return ExitCode::FAILURE;
        }
        Err(e) => {
            error!("Failed to uninstall service: {}", e);
            return ExitCode::FAILURE;
        }
    }

    // Perform data cleanup based on options
    let options = CleanupOptions { purge, keep_logs };
    let result = cleanup_data(&options);
    print_cleanup_summary(&result);

    if !result.errors.is_empty() {
        warn!("Uninstallation completed with some warnings.");
    } else if purge {
        info!("Agent completely removed.");
    } else {
        info!(
            "Agent service removed. Configuration and data preserved. Use '--purge' to remove all data."
        );
    }

    ExitCode::SUCCESS
}

/// Start the service.
fn handle_start() -> ExitCode {
    match service::start_service() {
        Ok(()) => {
            info!("Service started.");
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::AlreadyRunning) => {
            info!("Service is already running.");
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::NotInstalled) => {
            warn!("Service is not installed. Run 'sentinel-agent install' first.");
            ExitCode::FAILURE
        }
        Err(e) => {
            error!("Failed to start service: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// Run the root helper that performs privileged actions for the desktop app.
///
/// It runs no detection, no sync and no GUI: it only restores the firewall
/// state after a restart and answers requests on the local socket.
fn handle_privileged_helper(log_level: &str) -> ExitCode {
    init_logging(log_level);
    if !agent_core::service::is_admin() {
        error!("The privileged helper must run as root/Administrator");
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            error!("Cannot start the async runtime: {}", e);
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        agent_core::edr_actions::reconcile_pending_blocks().await;
        agent_core::edr_actions::account::reconcile_pending_locks().await;
        agent_core::host_isolation::reconcile_host_isolation().await;
        match agent_core::privileged::serve().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                error!("Privileged helper stopped: {}", e);
                ExitCode::FAILURE
            }
        }
    })
}

/// Stop the service.
fn handle_stop() -> ExitCode {
    match service::stop_service() {
        Ok(()) => {
            info!("Service stopped.");
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::NotRunning) => {
            info!("Service is not running.");
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::NotInstalled) => {
            info!("Service is not installed.");
            ExitCode::FAILURE
        }
        Err(e) => {
            error!("Failed to stop service: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// Show service status.
fn handle_inventory() -> ExitCode {
    let inventory = agent_scanner::inventory::collect();
    match serde_json::to_string_pretty(&inventory) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("Failed to print the inventory: {}", e);
            ExitCode::FAILURE
        }
    }
}

fn handle_status() -> ExitCode {
    match service::get_service_state() {
        Ok(state) => {
            info!("Service status: {}", state);
            ExitCode::SUCCESS
        }
        Err(service::ServiceError::NotInstalled) => {
            info!("Service is not installed.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("Failed to get service status: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// Run in foreground mode.
#[allow(unused_variables)] // log_level used only with "gui" feature
#[allow(unused_mut)] // mut needed on Windows with gui feature for headless fallback
fn handle_run(config_path: Option<String>, mut no_tray: bool, log_level: &str) -> ExitCode {
    use agent_storage::{Database, DatabaseConfig, KeyManager};
    use agent_sync::EnrollmentManager;

    info!("Starting Sentinel GRC Agent in foreground mode");
    // A database a `sudo` command created is not writable by this account
    // (the macOS LaunchAgent): say so once, with the fix.
    #[cfg(unix)]
    service::data_dir::report_unwritable_store();

    // Load configuration
    let mut config = match AgentConfig::load(config_path.as_deref()) {
        Ok(config) => config,
        Err(e) => {
            warn!("No config found, using defaults: {}", e);
            AgentConfig::default()
        }
    };

    // Initialize database for enrollment check
    let db_config = DatabaseConfig::default();
    let key_manager = match KeyManager::new() {
        Ok(km) => km,
        Err(e) => {
            // If encryption is lost and agent is NOT enrolled, we can safely reset.
            // This happens after MSI upgrades if DPAPI context changes.
            if let agent_storage::StorageError::EncryptionLost(_) = &e {
                // A standalone agent's database is its only copy of the local
                // history: it is never reset here.
                if !config.is_ready() {
                    warn!(
                        "Encryption context lost on un-enrolled agent. Resetting database to recover."
                    );
                    let db_path = std::path::PathBuf::from(&config.db_path);
                    #[cfg(windows)]
                    let key_file = "key.dpapi";
                    #[cfg(not(windows))]
                    let key_file = ".sentinel-key";
                    let key_path = db_path
                        .parent()
                        .map(|p| p.join(key_file))
                        .unwrap_or_else(|| std::path::PathBuf::from(key_file));

                    // Back up existing DB before deleting
                    if db_path.exists() {
                        let backup_path = db_path.with_extension("db.bak");
                        if let Err(e) = std::fs::rename(&db_path, &backup_path) {
                            warn!("Failed to backup database: {}", e);
                            let _ = std::fs::remove_file(&db_path);
                        } else {
                            info!("Backed up old database to {:?}", backup_path);
                        }
                    }
                    if let Err(e) = std::fs::remove_file(&key_path) {
                        warn!("Failed to remove old key file: {}", e);
                    }

                    // Retry once
                    match KeyManager::new() {
                        Ok(km) => km,
                        Err(retry_err) => {
                            error!("Failed to recover from encryption loss: {}", retry_err);
                            #[cfg(windows)]
                            if !no_tray {
                                show_fatal_error(&format!(
                                    "Erreur critique de chiffrement : {}\n\nL'agent ne peut pas démarrer.",
                                    retry_err
                                ));
                            }
                            return ExitCode::FAILURE;
                        }
                    }
                } else {
                    error!(
                        "Encryption context lost on ENROLLED agent. Manual recovery required: {}",
                        e
                    );
                    #[cfg(windows)]
                    if !no_tray {
                        show_fatal_error(&format!(
                            "Clé de chiffrement perdue sur un agent déjà enrôlé : {}\n\nUne intervention manuelle ou un ré-enrôlement est requis.\n\nErreur : {}",
                            e, e
                        ));
                    }
                    return ExitCode::FAILURE;
                }
            } else {
                error!("Failed to initialize key manager: {}", e);
                #[cfg(windows)]
                if !no_tray {
                    show_fatal_error(&format!(
                        "Échec de l'initialisation de la clé de sécurité : {}\n\nL'agent ne peut pas démarrer.",
                        e
                    ));
                }
                return ExitCode::FAILURE;
            }
        }
    };

    let db = match Database::open(db_config.clone(), &key_manager) {
        Ok(db) => db,
        Err(e) => {
            // If encryption verification fails and agent is NOT enrolled, reset DB and key
            // to recover. This can happen when the DB was created without encryption or with
            // a different key (e.g. after an upgrade or platform key context change).
            let is_encryption_error = matches!(&e, agent_storage::StorageError::Encryption(_));
            if is_encryption_error && !config.is_ready() {
                warn!(
                    "Database encryption mismatch on un-enrolled agent: {}. Resetting to recover.",
                    e
                );
                let db_path = std::path::PathBuf::from(&config.db_path);
                #[cfg(windows)]
                let key_file = "key.dpapi";
                #[cfg(not(windows))]
                let key_file = ".sentinel-key";
                let key_path = db_path
                    .parent()
                    .map(|p| p.join(key_file))
                    .unwrap_or_else(|| std::path::PathBuf::from(key_file));

                // Back up existing DB before deleting
                if db_path.exists() {
                    let backup_path = db_path.with_extension("db.bak");
                    if let Err(e) = std::fs::rename(&db_path, &backup_path) {
                        warn!("Failed to backup database: {}", e);
                        let _ = std::fs::remove_file(&db_path);
                    } else {
                        info!("Backed up old database to {:?}", backup_path);
                    }
                }
                if let Err(e) = std::fs::remove_file(&key_path) {
                    warn!("Failed to remove old key file: {}", e);
                }

                // Recreate key manager and database
                let key_manager = match KeyManager::new() {
                    Ok(km) => km,
                    Err(retry_err) => {
                        error!("Failed to recover key manager after reset: {}", retry_err);
                        return ExitCode::FAILURE;
                    }
                };
                match Database::open(db_config, &key_manager) {
                    Ok(db) => {
                        info!("Database recreated successfully after encryption reset");
                        db
                    }
                    Err(retry_err) => {
                        error!("Failed to open database after reset: {}", retry_err);
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                error!("Failed to open database: {}", e);
                return ExitCode::FAILURE;
            }
        }
    };

    // Create runtime for enrollment check
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            error!("Failed to create Tokio runtime: {}", e);
            return ExitCode::FAILURE;
        }
    };

    // Check if enrolled
    let enrollment_manager = EnrollmentManager::new(&config, &db);
    let is_enrolled = rt
        .block_on(enrollment_manager.is_enrolled())
        .unwrap_or(false);
    let standalone = config.standalone;
    if standalone {
        info!("Standalone mode: no platform, local protection only");
        if is_enrolled {
            warn!(
                "Stored platform credentials are ignored while \"standalone\": true; \
                 run `sentinel-agent standalone --disable` to reconnect"
            );
        }
    }
    // Credentials only matter to a connected agent.
    let is_enrolled = is_enrolled && !standalone;

    // If enrolled, load credentials from database into config so AgentRuntime can use them
    if is_enrolled {
        use agent_sync::CredentialsRepository;
        let credentials_repo = CredentialsRepository::new(&db);
        if let Ok(Some(creds)) = rt.block_on(credentials_repo.load()) {
            config.agent_id = Some(creds.agent_id.to_string());
            config.organization_id = Some(creds.organization_id.to_string());
            config.client_certificate = Some(creds.client_certificate.clone());
            config.client_key = Some(creds.client_private_key.clone());
            info!(
                "Loaded agent credentials from database: agent={}, org={}",
                creds.agent_id, creds.organization_id
            );
        }
    }

    // ── GUI mode: delegate enrollment + runtime to GUI ──
    // On Windows Server or headless environments, the GUI may fail to
    // initialize (no GPU, no display). Detect this early and fall back
    // to headless mode automatically.
    #[cfg(feature = "gui")]
    if !no_tray {
        // On Windows Server without any display (e.g. Server Core, headless VM
        // with no RDP session), skip the GUI entirely.  The wgpu renderer can
        // software-render via WARP even without a GPU, but it still needs at
        // least one display monitor to create a window.
        #[cfg(target_os = "windows")]
        if is_windows_server() {
            if has_usable_display() {
                info!(
                    "Windows Server with display detected — GUI will use software rendering (WARP) if no GPU is present"
                );
            } else {
                info!(
                    "Windows Server without display detected — starting in headless mode (no GUI)"
                );
                no_tray = true;
            }
        }

        if !no_tray {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_with_gui(config.clone(), is_enrolled || standalone, log_level)
            })) {
                Ok(ExitCode::SUCCESS) => return ExitCode::SUCCESS,
                Ok(_) => {
                    warn!("GUI exited with error. Falling back to headless mode.");
                }
                Err(_) => {
                    warn!(
                        "GUI panicked during startup (likely no display/GPU). Falling back to headless mode."
                    );
                }
            }
            // Fall through to headless mode below
            no_tray = true;
        }
    }

    // ── Legacy / headless enrollment flow ──
    if !is_enrolled && !standalone {
        info!("Agent not enrolled. Requesting enrollment token.");

        // Try to get token from config or prompt user. Headless (a service
        // manager, `run --no-tray`), wait for `sentinel-agent enroll`
        // instead of exiting, which launchd and systemd would answer with a
        // restart loop: nothing runs meanwhile.
        let mut token = config.enrollment_token.clone();
        if token.is_none() && no_tray {
            let never = std::sync::atomic::AtomicBool::new(false);
            let Some(ready) = rt.block_on(service::enrollment_wait::wait_for_enrollment(
                config.clone(),
                &db,
                &never,
            )) else {
                return ExitCode::SUCCESS;
            };
            config = ready;
            token = config.enrollment_token.clone();
            if let Ok(Some(creds)) = rt.block_on(agent_sync::CredentialsRepository::new(&db).load())
            {
                config.agent_id = Some(creds.agent_id.to_string());
                config.organization_id = Some(creds.organization_id.to_string());
                config.client_certificate = Some(creds.client_certificate.clone());
                config.client_key = Some(creds.client_private_key.clone());
            }
        } else if token.is_none() {
            token = show_enrollment_dialog();
        }

        match token {
            _ if config.agent_id.is_some() || config.standalone => {}
            Some(token) => {
                config.enrollment_token = Some(token.clone());
                let enrollment_manager = EnrollmentManager::new(&config, &db);

                info!("Enrolling agent...");
                match rt.block_on(enrollment_manager.ensure_enrolled()) {
                    Ok(creds) => {
                        config.agent_id = Some(creds.agent_id.to_string());
                        info!("Enrollment successful! Agent ID: {}", creds.agent_id);
                    }
                    Err(e) => {
                        error!("Enrollment failed: {}", e);
                        show_error_dialog(
                            "Échec de l'enrôlement",
                            &format!(
                                "L'enrôlement a échoué: {}\n\nVérifiez que le token est valide et non expiré.",
                                e
                            ),
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            None => {
                return ExitCode::FAILURE;
            }
        }
    }

    // Create runtime with enrolled config and database
    let db = std::sync::Arc::new(db);
    let runtime = AgentRuntime::new(config).with_database(db);
    let shutdown = runtime.shutdown_signal();

    // Acquire the runtime mutex so other processes (GUI) know we own the runtime.
    #[cfg(windows)]
    let _runtime_mutex = try_acquire_runtime_mutex();
    #[cfg(windows)]
    if _runtime_mutex.is_some() {
        info!("Acquired runtime mutex for foreground mode");
    }

    // Set up Ctrl+C handler
    ctrlc_handler(shutdown.clone());

    if no_tray {
        // Headless mode
        info!("Running in headless mode (no tray icon)");
        let rt = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt,
            Err(e) => {
                error!("Failed to create Tokio runtime: {}", e);
                return ExitCode::FAILURE;
            }
        };
        match rt.block_on(runtime.run()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                error!("Agent error: {}", e);
                ExitCode::FAILURE
            }
        }
    } else {
        #[cfg(feature = "tray")]
        {
            run_with_tray(runtime)
        }
        #[cfg(not(feature = "tray"))]
        {
            info!("Tray feature not enabled, running in headless mode");
            let rt = match tokio::runtime::Runtime::new() {
                Ok(rt) => rt,
                Err(e) => {
                    error!("Failed to create Tokio runtime: {}", e);
                    return ExitCode::FAILURE;
                }
            };
            match rt.block_on(runtime.run()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    error!("Agent error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

/// Run the agent with a system tray icon.
#[cfg(feature = "tray")]
fn run_with_tray(runtime: AgentRuntime) -> ExitCode {
    info!("Starting with system tray icon");

    let shutdown = runtime.shutdown_signal();

    // Create the tao event loop (required for tray icon on macOS)
    #[allow(unused_mut)] // mut needed on macOS for set_activation_policy
    let mut event_loop = EventLoopBuilder::new().build();

    // On macOS, set activation policy to Accessory (no dock icon, no window)
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    // Create tray icon
    let (agent_tray, _command_rx): (tray::AgentTray, _) =
        match tray::AgentTray::new(shutdown.clone()) {
            Ok(tray) => tray,
            Err(e) => {
                warn!(
                    "Failed to create tray icon: {}. Running in headless mode.",
                    e
                );
                // Fall back to headless mode
                let rt = match tokio::runtime::Runtime::new() {
                    Ok(rt) => rt,
                    Err(e) => {
                        error!("Failed to create Tokio runtime: {}", e);
                        return ExitCode::FAILURE;
                    }
                };
                return match rt.block_on(runtime.run()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        error!("Agent error: {}", e);
                        ExitCode::FAILURE
                    }
                };
            }
        };

    // Create Tokio runtime for async operations
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            error!("Failed to create Tokio runtime: {}", e);
            return ExitCode::FAILURE;
        }
    };

    // Spawn the agent loop in a background task
    // Note: We use _ prefix because event_loop.run() never returns,
    // so we can't await this handle. The agent runs until tray shutdown.
    let _agent_handle = rt.spawn(async move { runtime.run().await });

    // Use set_event_handler (recommended by tray-icon for tao/winit users)
    // instead of channel-based receiver for reliable event delivery on Windows.
    let menu_events: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<MenuEvent>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let tray_events: std::sync::Arc<
        std::sync::Mutex<std::collections::VecDeque<tray_icon::TrayIconEvent>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));

    let menu_q = menu_events.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Ok(mut q) = menu_q.lock() {
            q.push_back(event);
        }
    }));

    let tray_q = tray_events.clone();
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event: tray_icon::TrayIconEvent| {
        if let Ok(mut q) = tray_q.lock() {
            q.push_back(event);
        }
    }));

    info!("Sentinel GRC Agent is running. Use tray icon to pause, resume, or quit.");

    // Run the tao event loop (required for tray to work on macOS)
    // Note: event_loop.run() never returns - it exits the process directly
    let mut shutdown_logged = false;
    event_loop.run(move |_event, _, control_flow| {
        // Check if shutdown was requested first
        if shutdown.load(Ordering::SeqCst) {
            if !shutdown_logged {
                info!("Shutdown requested, stopping agent...");
                shutdown_logged = true;
            }
            *control_flow = ControlFlow::Exit;
            return;
        }

        // Drain tray icon click events
        if let Ok(mut q) = tray_events.lock() {
            while let Some(event) = q.pop_front() {
                debug!("Tray icon event: {:?}", event);
                if let tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } = event
                {
                    info!("Tray icon left-clicked, opening web console");
                    // Open the web console dashboard instead of spawning a new process
                    if let Err(e) = open::that(format!("{}/dashboard", tray::branding::CONSOLE)) {
                        warn!("Failed to open web console: {}", e);
                    }
                }
            }
        }

        // Drain menu events
        if let Ok(mut q) = menu_events.lock() {
            while let Some(event) = q.pop_front() {
                agent_tray.handle_menu_event(&event);
            }
        }

        // Use WaitUntil with 200ms interval for responsive event processing
        // This keeps CPU near 0% while still responding promptly to clicks
        *control_flow = ControlFlow::WaitUntil(
            std::time::Instant::now() + std::time::Duration::from_millis(200),
        );
    })
}

/// Run the agent with the egui desktop GUI.
///
/// Reload all alert rules and webhooks from SQLite and emit AlertingLoaded.
#[cfg(feature = "gui")]
async fn emit_alerting_loaded_from_db(
    db: &agent_storage::Database,
    tx: &std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) {
    let alert_repo = agent_storage::repositories::grc::AlertRuleRepository::new(db);
    let webhook_repo = agent_storage::repositories::grc::WebhookRepository::new(db);
    let stored_rules = alert_repo.get_all().await.unwrap_or_default();
    let stored_webhooks = webhook_repo.get_all().await.unwrap_or_default();
    // Outcome of the last alert sent to each webhook.
    let deliveries = webhook_repo.delivery_status().await.unwrap_or_default();

    let gui_rules: Vec<agent_gui::dto::AlertRule> = stored_rules
        .iter()
        .map(|s| {
            let id = s.id.clone();
            let severity_threshold = s.severity_threshold.as_deref().map(|sev| match sev {
                "critical" | "Critical" => agent_gui::dto::Severity::Critical,
                "high" | "High" => agent_gui::dto::Severity::High,
                "low" | "Low" => agent_gui::dto::Severity::Low,
                "info" | "Info" => agent_gui::dto::Severity::Info,
                _ => agent_gui::dto::Severity::Medium,
            });
            let rule_type = match s.rule_type.as_str() {
                "TypeFilter" | "DetectionType" => agent_gui::dto::AlertRuleType::TypeFilter,
                "EscalationDelay" | "Escalation" => agent_gui::dto::AlertRuleType::EscalationDelay,
                _ => agent_gui::dto::AlertRuleType::SeverityThreshold,
            };
            let detection_types: Vec<String> =
                serde_json::from_str(&s.detection_types).unwrap_or_default();
            let created_at = chrono::DateTime::parse_from_rfc3339(&s.created_at)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .unwrap_or_else(|_| chrono::Utc::now());

            agent_gui::dto::AlertRule {
                id,
                name: s.name.clone(),
                rule_type,
                severity_threshold,
                detection_types,
                escalation_minutes: s.escalation_minutes.map(|v| v as u32),
                enabled: s.enabled,
                created_at,
            }
        })
        .collect();

    let gui_webhooks: Vec<agent_gui::dto::WebhookConfig> = stored_webhooks
        .iter()
        .map(|s| {
            let id = s.id.clone();
            let delivery = deliveries.get(&s.id);
            agent_gui::dto::WebhookConfig {
                id,
                name: s.name.clone(),
                url: s.url.clone(),
                format: s.events.clone(),
                enabled: s.enabled,
                last_sent: delivery
                    .and_then(|d| d.last_sent.as_deref())
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.with_timezone(&chrono::Utc)),
                error: delivery.and_then(|d| d.last_error.clone()),
            }
        })
        .collect();

    let _ = tx.send(agent_gui::events::AgentEvent::AlertingLoaded {
        rules: gui_rules,
        webhooks: gui_webhooks,
    });
}

/// The GUI handles enrollment (if not yet enrolled), dashboard, and all
/// pages.  The agent runtime is spawned in a background thread.
#[cfg(feature = "gui")]
fn run_with_gui(config: AgentConfig, enrolled: bool, log_level: &str) -> ExitCode {
    use agent_gui::enrollment::EnrollmentCommand;
    use agent_gui::events::{AgentEvent, GuiCommand};
    use std::sync::mpsc;

    // Single-instance guard: prevent multiple GUI windows in the same session.
    #[cfg(windows)]
    let _gui_mutex = match try_acquire_gui_mutex() {
        Some(h) => Some(h),
        None => {
            // Another GUI is already running — bail out silently.
            warn!("Another Sentinel Agent GUI is already running in this session");
            return ExitCode::SUCCESS;
        }
    };

    // Initialize logging with the GUI terminal bridge.
    // This installs a custom tracing layer that captures all tracing events
    // and forwards them to the GUI terminal page.
    let tracing_bridge = agent_core::init_logging_with_terminal(log_level);
    // "Ouvrir les logs" opens the folder the logger really writes to.
    if let Some(dir) = agent_core::logging::active_log_dir() {
        agent_gui::tray_bridge::set_logs_dir(dir.to_path_buf());
    }

    info!(
        "Starting Sentinel Agent with egui GUI (enrolled={})",
        enrolled
    );

    let (event_tx, event_rx) = mpsc::channel::<AgentEvent>();
    let (command_tx, command_rx) = mpsc::channel::<GuiCommand>();
    let (enrollment_tx, enrollment_rx) = mpsc::channel::<EnrollmentCommand>();

    // Connect the tracing bridge so log events flow to the GUI terminal
    tracing_bridge.set_sender(event_tx.clone());

    // Spawn background thread for runtime + enrollment
    let bg_event_tx = event_tx.clone();
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt,
            Err(e) => {
                tracing::error!(
                    "Failed to create Tokio runtime in GUI background thread: {}",
                    e
                );
                return;
            }
        };
        rt.block_on(gui_background(
            config,
            enrolled,
            bg_event_tx,
            command_rx,
            enrollment_rx,
        ));
    });

    // Launch GUI on main thread (blocks until window closes)
    match agent_gui::run_gui(enrolled, event_rx, command_tx, enrollment_tx) {
        Ok(()) => {
            info!("GUI exited normally");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("GUI error: {}", e);
            ExitCode::FAILURE
        }
    }
}

/// What the GUI's background thread runs: the enrollment when the agent is
/// not enrolled yet, then the command dispatcher and the agent runtime.
#[cfg(feature = "gui")]
async fn gui_background(
    config: AgentConfig,
    enrolled: bool,
    bg_event_tx: std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
    command_rx: std::sync::mpsc::Receiver<agent_gui::events::GuiCommand>,
    enrollment_rx: std::sync::mpsc::Receiver<agent_gui::enrollment::EnrollmentCommand>,
) {
    let mut config = config;

    // ── Handle enrollment from GUI if not yet enrolled ──
    if !enrolled && !gui_enrollment(&mut config, &bg_event_tx, &enrollment_rx).await {
        return;
    }

    // ── Run the agent runtime ──
    let db_arc = open_gui_database().await;

    // ── Standalone: keep listening for a "connect later" enrollment ──
    // The wizard reopened from the settings sends its token on the
    // enrollment channel; nobody else reads it once the runtime runs.
    if config.standalone {
        let listener_config = config.clone();
        let listener_events = bg_event_tx.clone();
        agent_core::supervised_tasks::spawn_logged("platform connection listener", async move {
            listen_for_platform_connection(enrollment_rx, listener_config, listener_events).await;
        });
    }

    let db_for_commands = db_arc.clone();
    let mut runtime = AgentRuntime::new(config);
    if let Some(ref db) = db_arc {
        runtime = runtime.with_database(db.clone());
    }
    runtime.set_gui_event_tx(bg_event_tx.clone());
    let sync_client = runtime.sync_client();
    let handle = runtime.handle();

    let remote_ai = load_remote_ai(db_for_commands.as_ref(), &bg_event_tx).await;

    // Initialize LLM service for AI-powered analysis
    #[cfg(feature = "llm")]
    let llm_service = init_gui_llm(&runtime, &bg_event_tx).await;
    #[cfg(not(feature = "llm"))]
    let llm_service: Option<std::sync::Arc<()>> = None;

    let audit_trail_for_commands =
        db_arc
            .as_ref()
            .map(|db_ptr: &std::sync::Arc<agent_storage::Database>| {
                std::sync::Arc::new(agent_core::audit_trail::LocalAuditTrail::new(
                    db_ptr.clone(),
                ))
            });

    #[cfg(feature = "voice")]
    let voice_service = Some(std::sync::Arc::new(agent_core::voice::VoiceService::new(
        bg_event_tx.clone(),
    )));
    // Cancellation flag of the assistant answer being generated.
    let llm_cancel: std::sync::Arc<
        std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));
    #[cfg(not(feature = "voice"))]
    let _voice_service: Option<std::sync::Arc<agent_core::voice::VoiceService>> = None;

    // Spawn command processor
    let companion_events = bg_event_tx.clone();
    let ctx = gui_commands::CommandContext {
        handle: handle.clone(),
        events: bg_event_tx,
        db: db_for_commands,
        sync_client,
        llm_service,
        audit_trail: audit_trail_for_commands,
        #[cfg(feature = "voice")]
        voice_service,
        llm_cancel,
        remote_ai,
        tasks: agent_core::supervised_tasks::TaskSet::new("interface commands"),
    };
    let service_is_running = background_service_is_running().await;

    // Companion of a background service: what the service runs goes to it
    // over the service channel, its events come back the same way, and the
    // handlers below only keep what belongs to this session.
    let command_rx = if service_is_running {
        start_companion(command_rx, companion_events)
    } else {
        command_rx
    };
    agent_core::supervised_tasks::spawn_logged(
        "interface commands",
        gui_commands::run(ctx, command_rx),
    );

    if service_is_running {
        info!(
            "SentinelGRCAgent service is running — GUI entering companion mode (no duplicate runtime)"
        );
        wait_for_shutdown_request(&handle).await;
    } else {
        // No service running — run the full agent runtime.
        if let Err(e) = runtime.run().await {
            error!("Agent runtime error: {}", e);
        }
    }
}

/// Connect this interface to the background service and split its
/// commands: returns the commands that stay in this process.
#[cfg(feature = "gui")]
fn start_companion(
    commands: std::sync::mpsc::Receiver<agent_gui::events::GuiCommand>,
    events: std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) -> std::sync::mpsc::Receiver<agent_gui::events::GuiCommand> {
    let (local_tx, local_rx) = std::sync::mpsc::channel();
    let (service, queue) = agent_core::gui_ipc::client::handle();
    #[cfg(windows)]
    agent_core::supervised_tasks::spawn_logged(
        "service channel",
        agent_core::gui_ipc::client::run(agent_core::gui_ipc::pipe::connect, events.clone(), queue),
    );
    // Only Windows runs the agent as a service next to the interface.
    #[cfg(not(windows))]
    drop(queue);
    std::thread::spawn(move || route_companion_commands(commands, local_tx, service, events));
    local_rx
}

/// Send each command of a companion interface where it runs: the service
/// (see [`gui_commands::runs_in_service`]) or this process.
#[cfg(feature = "gui")]
fn route_companion_commands(
    commands: std::sync::mpsc::Receiver<agent_gui::events::GuiCommand>,
    local: std::sync::mpsc::Sender<agent_gui::events::GuiCommand>,
    service: agent_core::gui_ipc::ClientHandle,
    events: std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) {
    use agent_core::gui_ipc::Outbound;
    use agent_gui::events::{AgentEvent, GuiCommand, ServiceAdminOutcome};

    // An outage is said once in a while, not once per click.
    const NOTICE_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
    let mut last_notice: Option<std::time::Instant> = None;

    for command in commands {
        let outbound = match command {
            // The service owns its settings: the preferences saved by this
            // interface are not pushed to it.
            GuiCommand::RestoreSettings { .. } => continue,
            GuiCommand::ServiceAdminUnlock { password } => Outbound::Unlock(password),
            GuiCommand::ServiceAdminSetPassword { password } => Outbound::SetPassword(password),
            GuiCommand::ServiceAdminLock => Outbound::Lock,
            command if gui_commands::runs_in_service(&command) => Outbound::Command(command),
            command => {
                if local.send(command).is_err() {
                    return;
                }
                continue;
            }
        };
        let answer_expected = matches!(outbound, Outbound::Unlock(_) | Outbound::SetPassword(_));
        let is_command = matches!(outbound, Outbound::Command(_));
        if service.send(outbound).is_ok() {
            continue;
        }
        let event = if answer_expected {
            // The administrator dialog is waiting for an answer.
            AgentEvent::ServiceAdmin {
                outcome: ServiceAdminOutcome::Refused {
                    message: "Le service Sentinel est injoignable.".to_string(),
                },
            }
        } else if is_command && last_notice.is_none_or(|at| at.elapsed() >= NOTICE_EVERY) {
            last_notice = Some(std::time::Instant::now());
            AgentEvent::Notification {
                notification: agent_gui::dto::GuiNotification::error(
                    "Action non transmise",
                    "Le service Sentinel est injoignable : l'action n'a pas été envoyée.",
                ),
            }
        } else {
            continue;
        };
        if events.send(event).is_err() {
            return;
        }
    }
}

/// Serve the desktop interface from the service: the agent's events go to
/// the service channel, and the commands received on it go to the same
/// handlers as those of an interface that runs the agent itself. The
/// assistant and the voice are not here: they belong to the user's session
/// (see [`gui_commands::runs_in_service`]).
#[cfg(feature = "gui")]
#[cfg_attr(not(windows), allow(dead_code))]
fn attach_service_channel(
    runtime: &mut AgentRuntime,
    db: &std::sync::Arc<agent_storage::Database>,
    rt: &tokio::runtime::Handle,
) {
    use agent_core::gui_ipc;
    use std::sync::Arc;

    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let (command_tx, command_rx) = std::sync::mpsc::channel();
    runtime.set_gui_event_tx(event_tx.clone());

    // What user processes must not write: the administrator password's
    // hash and the settings the service applies again when it restarts.
    #[cfg(windows)]
    let store: Arc<dyn gui_ipc::SecureStore> = Arc::new(gui_ipc::pipe::RegistryStore);
    #[cfg(not(windows))]
    let store: Arc<dyn gui_ipc::SecureStore> = Arc::new(gui_ipc::MemoryStore::default());
    let hub = Arc::new(gui_ipc::Hub::new(
        gui_ipc::HubConfig::new(
            agent_common::constants::AGENT_VERSION,
            gui_commands::runs_in_service,
        ),
        store,
        command_tx,
    ));

    // The agent emits on a plain channel and never waits: a thread hands
    // each event to the fan-out, which drops rather than blocks.
    let fan_out = hub.clone();
    let pump = std::thread::Builder::new()
        .name("service-channel-events".to_string())
        .spawn(move || {
            for event in event_rx {
                fan_out.publish(&event);
            }
        });
    if let Err(e) = pump {
        error!("Service channel disabled: no thread for its events ({})", e);
        return;
    }

    let ctx = gui_commands::CommandContext {
        handle: runtime.handle(),
        events: event_tx,
        db: Some(db.clone()),
        sync_client: runtime.sync_client(),
        llm_service: None,
        audit_trail: Some(Arc::new(agent_core::audit_trail::LocalAuditTrail::new(
            db.clone(),
        ))),
        #[cfg(feature = "voice")]
        voice_service: None,
        llm_cancel: Arc::new(std::sync::Mutex::new(None)),
        remote_ai: agent_core::remote_ai::RemoteAi::default(),
        tasks: agent_core::supervised_tasks::TaskSet::new("interface commands"),
    };
    let db = db.clone();
    let settings = hub.clone();
    rt.spawn(async move {
        // The tables the handlers read and write.
        apply_gui_migrations(&db).await;
        let restored = settings.restore_settings();
        if restored > 0 {
            info!("Service channel: {} saved setting(s) applied", restored);
        }
        gui_commands::run(ctx, command_rx).await;
    });
    #[cfg(windows)]
    rt.spawn(gui_ipc::pipe::serve(hub));
    #[cfg(not(windows))]
    drop(hub);
}

/// Companion mode: wait until the GUI requests shutdown.
#[cfg(feature = "gui")]
async fn wait_for_shutdown_request(handle: &agent_core::RuntimeHandle) {
    loop {
        if handle.is_shutdown_requested() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// Whether the background service already runs the agent. If it does, the
/// desktop app skips the full agent runtime to avoid duplicate scans,
/// heartbeats and sync: the service handles all of that and the app is
/// only the user interface.
///
/// Two-layer detection:
/// 1. Try a named mutex (`Global\SentinelAgentRuntime`) — if the service
///    holds it, we know immediately.
/// 2. Fall back to SCM query with retries (handles boot-time race where
///    the service is still in StartPending).
#[cfg(all(feature = "gui", windows))]
async fn background_service_is_running() -> bool {
    // Layer 1: Named mutex — fast, non-racy check.
    let mutex_held = is_runtime_mutex_held();

    // Layer 2: SCM query with retries to handle StartPending.
    let scm_running = if !mutex_held {
        let mut running = false;
        for attempt in 0..5 {
            match crate::service::get_service_state() {
                Ok(crate::service::ServiceState::Running) => {
                    running = true;
                    break;
                }
                Ok(crate::service::ServiceState::Starting) => {
                    // Service is starting — wait and retry.
                    info!(
                        "Service is starting (attempt {}/5), waiting...",
                        attempt + 1
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                _ => break, // Not installed or stopped — no point retrying.
            }
        }
        running
    } else {
        true
    };

    mutex_held || scm_running
}

/// Whether the background service already runs the agent: only Windows
/// installs one next to the desktop app.
#[cfg(all(feature = "gui", not(windows)))]
async fn background_service_is_running() -> bool {
    false
}

/// Start the local AI model service for the interface and tell it the
/// state of the model.
#[cfg(all(feature = "gui", feature = "llm"))]
async fn init_gui_llm(
    runtime: &AgentRuntime,
    bg_event_tx: &std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) -> Option<std::sync::Arc<agent_core::llm_service::LLMService>> {
    use agent_gui::events::AgentEvent;

    let svc = agent_core::llm_service::LLMService::new(None).await;
    match svc {
        Ok(s) => {
            let arc_svc = std::sync::Arc::new(s);
            // Emit initial LLM status to GUI
            let status = arc_svc.get_status().await;
            let (model_name, status_str, mem) = match &status {
                agent_core::llm_service::LLMServiceStatus::Ready {
                    model_name,
                    memory_usage_mb,
                    ..
                } => (model_name.clone(), "ready".to_string(), *memory_usage_mb),
                agent_core::llm_service::LLMServiceStatus::Error(reason) => {
                    ("N/A".to_string(), format!("error: {}", reason), 0)
                }
                _ => ("N/A".to_string(), "not_configured".to_string(), 0),
            };
            let _ = bg_event_tx.send(AgentEvent::LlmStatusUpdate {
                model_name,
                status: status_str,
                inference_count: 0,
                memory_mb: mem,
            });
            info!("LLM service initialized for command processing");
            runtime.set_llm_loaded(true);
            Some(arc_svc)
        }
        Err(e) => {
            warn!("Failed to init LLM service: {}", e);
            let _ = bg_event_tx.send(AgentEvent::LlmStatusUpdate {
                model_name: "N/A".to_string(),
                status: format!("error: {}", e),
                inference_count: 0,
                memory_mb: 0,
            });
            None
        }
    }
}

/// The AI provider saved in the settings, shown to the interface.
#[cfg(feature = "gui")]
async fn load_remote_ai(
    db: Option<&std::sync::Arc<agent_storage::Database>>,
    bg_event_tx: &std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) -> agent_core::remote_ai::RemoteAi {
    let mut remote_ai = agent_core::remote_ai::RemoteAi::default();
    if let Some(db) = db {
        match agent_core::remote_ai::RemoteAi::load(db).await {
            Ok(saved) => remote_ai = saved,
            Err(message) => agent_core::remote_ai::feedback(bg_event_tx, message),
        }
    }
    let _ = bg_event_tx.send(remote_ai.event());
    remote_ai
}

/// Open the encrypted database for the desktop app and bring its tables
/// up to date. `None` when it cannot be opened: the agent then runs
/// without sync services.
#[cfg(feature = "gui")]
async fn open_gui_database() -> Option<std::sync::Arc<agent_storage::Database>> {
    // Open database for sync services
    let db_arc = {
        use agent_storage::{Database, DatabaseConfig, KeyManager};
        let db_config = DatabaseConfig::default();
        match KeyManager::new().and_then(|km| Database::open(db_config, &km)) {
            Ok(db) => Some(std::sync::Arc::new(db)),
            Err(e) => {
                tracing::warn!("Failed to open database for sync services: {}", e);
                None
            }
        }
    };

    if let Some(ref db) = db_arc {
        apply_gui_migrations(db).await;
    }

    db_arc
}

/// Run the v2 persistence migrations (the tables the interface's command
/// handlers use: events, notifications, policy snapshots).
#[cfg(feature = "gui")]
async fn apply_gui_migrations(db: &std::sync::Arc<agent_storage::Database>) {
    match db
        .with_connection_mut(|conn| {
            agent_persistence::run_v2_migrations(conn)
                .map_err(|e| agent_storage::StorageError::Migration(e.to_string()))
        })
        .await
    {
        Ok(()) => info!("Persistence v2 migrations applied"),
        Err(e) => warn!("Failed to apply v2 migrations (non-fatal): {}", e),
    }
}

/// The enrollment asked for from the interface of an agent that is not
/// enrolled yet: a platform token, or the standalone mode. Returns `false`
/// when the operator cancelled or the interface is gone.
#[cfg(feature = "gui")]
async fn gui_enrollment(
    config: &mut AgentConfig,
    bg_event_tx: &std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
    enrollment_rx: &std::sync::mpsc::Receiver<agent_gui::enrollment::EnrollmentCommand>,
) -> bool {
    use agent_gui::enrollment::EnrollmentCommand;
    use agent_gui::events::AgentEvent;
    use std::sync::mpsc;

    loop {
        // Poll for enrollment commands (non-blocking in async)
        let cmd = loop {
            match enrollment_rx.try_recv() {
                Ok(cmd) => break Some(cmd),
                Err(mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(mpsc::TryRecvError::Disconnected) => break None,
            }
        };

        match cmd {
            Some(
                cmd @ (EnrollmentCommand::SubmitEnrollment { .. }
                | EnrollmentCommand::SubmitQr { .. }),
            ) => {
                if process_enrollment_submission(cmd, config, bg_event_tx).await {
                    // Wait for Finish before starting runtime
                    wait_for_finish(enrollment_rx).await;
                    return true;
                }
            }
            Some(EnrollmentCommand::SetupStandalone { admin_password }) => {
                info!("GUI setup: standalone mode chosen");
                if let Some(ref pw) = admin_password {
                    // Argon2id with a random per-install salt.
                    match agent_gui::admin_auth::hash_password(pw) {
                        Ok(hash) => {
                            let _ = bg_event_tx.send(AgentEvent::AdminPasswordSet { hash });
                        }
                        Err(e) => warn!("Admin password not stored: {}", e),
                    }
                }
                match AgentConfig::persist_standalone(true) {
                    Ok(path) => {
                        info!("Standalone mode saved to {}", path.display());
                        config.standalone = true;
                        if let Err(e) = bg_event_tx.send(AgentEvent::EnrollmentResult {
                            success: true,
                            message: "Mode autonome activé. Ce poste est protégé \
                                      localement, sans plateforme."
                                .to_string(),
                            agent_id: None,
                        }) {
                            error!("Failed to send standalone setup event: {}", e);
                        }
                        wait_for_finish(enrollment_rx).await;
                        return true;
                    }
                    Err(e) => {
                        warn!("Standalone setup failed: {}", e);
                        if let Err(e2) = bg_event_tx.send(AgentEvent::EnrollmentResult {
                            success: false,
                            message: format!("Impossible d'enregistrer le mode autonome : {}", e),
                            agent_id: None,
                        }) {
                            error!("Failed to send standalone failure event: {}", e2);
                        }
                    }
                }
            }
            Some(EnrollmentCommand::Cancel) | None => {
                info!("Enrollment cancelled or channel closed");
                return false;
            }
            Some(EnrollmentCommand::Finish) => {
                // User clicked finish on a retry -- just break
                return true;
            }
        }
    }
}

/// Perform enrollment using the current config. Returns the agent ID on success.
/// Enrollment result containing credentials needed by the runtime.
#[cfg(feature = "gui")]
struct EnrollmentResult {
    agent_id: String,
    organization_id: String,
    client_certificate: String,
    client_key: String,
}

/// The event that hands a new administrator password to the interface, as
/// an Argon2id hash with a random per-install salt. Only an enrollment that
/// succeeded produces one: the wizard can be opened from a running agent,
/// and a failed attempt must not replace the password that guards it.
#[cfg(feature = "gui")]
fn admin_password_event(
    enrolled: bool,
    admin_password: Option<&str>,
) -> Option<agent_gui::events::AgentEvent> {
    let password = admin_password.filter(|_| enrolled)?;
    match agent_gui::admin_auth::hash_password(password) {
        Ok(hash) => Some(agent_gui::events::AgentEvent::AdminPasswordSet { hash }),
        Err(e) => {
            warn!("Admin password not stored: {}", e);
            None
        }
    }
}

#[cfg(all(test, feature = "gui"))]
mod companion_routing_tests {
    use super::route_companion_commands;
    use agent_core::gui_ipc::Outbound;
    use agent_gui::events::{AgentEvent, GuiCommand, Secret, ServiceAdminOutcome};

    #[test]
    fn each_command_goes_to_the_process_that_runs_it() {
        let (commands_tx, commands) = std::sync::mpsc::channel();
        let (local_tx, local) = std::sync::mpsc::channel();
        let (events_tx, events) = std::sync::mpsc::channel();
        let (service, mut queue) = agent_core::gui_ipc::client::handle();
        for command in [
            GuiCommand::RestoreSettings {
                commands: vec![GuiCommand::SetLogLevel { level: 0 }],
            },
            GuiCommand::RunCheck,
            GuiCommand::LlmCancel,
            GuiCommand::ServiceAdminUnlock {
                password: Secret::new("phrase de passe solide"),
            },
            GuiCommand::Shutdown,
            GuiCommand::Pause,
        ] {
            commands_tx.send(command).unwrap();
        }
        drop(commands_tx);
        route_companion_commands(commands, local_tx, service, events_tx);

        assert!(matches!(
            queue.try_next(),
            Some(Outbound::Command(GuiCommand::RunCheck))
        ));
        assert!(matches!(queue.try_next(), Some(Outbound::Unlock(_))));
        assert!(matches!(
            queue.try_next(),
            Some(Outbound::Command(GuiCommand::Pause))
        ));
        assert!(
            queue.try_next().is_none(),
            "saved preferences are not pushed"
        );
        assert!(matches!(local.try_recv(), Ok(GuiCommand::LlmCancel)));
        assert!(
            matches!(local.try_recv(), Ok(GuiCommand::Shutdown)),
            "quitting the interface never stops the service"
        );
        assert!(local.try_recv().is_err());
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn a_full_queue_is_said_to_the_operator_and_to_the_waiting_dialog() {
        let (commands_tx, commands) = std::sync::mpsc::channel();
        let (local_tx, _local) = std::sync::mpsc::channel();
        let (events_tx, events) = std::sync::mpsc::channel();
        // Nobody drains the queue: it fills up, as with a service that
        // never answers.
        let (service, _queue) = agent_core::gui_ipc::client::handle();
        for _ in 0..600 {
            commands_tx.send(GuiCommand::RunCheck).unwrap();
        }
        commands_tx
            .send(GuiCommand::ServiceAdminUnlock {
                password: Secret::new("phrase de passe solide"),
            })
            .unwrap();
        drop(commands_tx);
        route_companion_commands(commands, local_tx, service, events_tx);

        let received: Vec<AgentEvent> = events.try_iter().collect();
        let notices = received
            .iter()
            .filter(|event| matches!(event, AgentEvent::Notification { .. }))
            .count();
        assert_eq!(notices, 1, "one notice for the outage, not one per command");
        assert!(matches!(
            received.last(),
            Some(AgentEvent::ServiceAdmin {
                outcome: ServiceAdminOutcome::Refused { .. }
            })
        ));
    }
}

#[cfg(all(test, feature = "gui"))]
mod admin_password_event_tests {
    use super::admin_password_event;
    use agent_gui::events::AgentEvent;

    #[test]
    fn a_failed_enrollment_never_replaces_the_administrator_password() {
        assert!(admin_password_event(false, Some("phrase de passe solide")).is_none());
    }

    #[test]
    fn a_successful_enrollment_hands_over_the_hash_of_the_password() {
        match admin_password_event(true, Some("phrase de passe solide")) {
            Some(AgentEvent::AdminPasswordSet { hash }) => {
                assert!(hash.starts_with("$argon2id$"), "{hash}");
            }
            _ => panic!("expected the administrator password event"),
        }
    }

    #[test]
    fn joining_a_platform_without_a_password_changes_nothing() {
        assert!(admin_password_event(true, None).is_none());
    }
}

/// Enroll with the platform on the GUI's behalf: the token (or QR payload)
/// goes to the server, the outcome goes back to the wizard as an
/// `EnrollmentResult`. Returns `true` when the agent is now enrolled.
#[cfg(feature = "gui")]
async fn process_enrollment_submission(
    cmd: agent_gui::enrollment::EnrollmentCommand,
    config: &mut AgentConfig,
    events: &std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) -> bool {
    use agent_gui::enrollment::EnrollmentCommand;
    use agent_gui::events::AgentEvent;
    match cmd {
        EnrollmentCommand::SubmitEnrollment {
            token,
            admin_password,
        } => {
            info!("GUI enrollment: received token");
            config.enrollment_token = Some(token);

            config.admin_password = admin_password.clone();

            // Open DB and attempt enrollment
            let result = enroll_with_config(config, admin_password.clone()).await;

            // The password becomes the interface's only once the enrollment
            // succeeded: a failed attempt (a wrong token typed by anyone at
            // the keyboard) must leave the current password untouched.
            if let Some(event) = admin_password_event(result.is_ok(), admin_password.as_deref()) {
                let _ = events.send(event);
            }
            if let Some(mut pw) = admin_password {
                zeroize::Zeroize::zeroize(&mut pw);
            }

            // Clear admin password from config after enrollment attempt
            // to minimize time sensitive data stays in memory.
            if let Some(ref mut pw) = config.admin_password {
                zeroize::Zeroize::zeroize(pw);
            }
            config.admin_password = None;
            match result {
                Ok(enrollment) => {
                    config.agent_id = Some(enrollment.agent_id.clone());
                    config.organization_id = Some(enrollment.organization_id.clone());
                    config.client_certificate = Some(enrollment.client_certificate);
                    config.client_key = Some(enrollment.client_key);
                    if let Err(e) = events.send(AgentEvent::EnrollmentResult {
                        success: true,
                        message: format!("Agent enrôlé avec succès.\nID : {}", enrollment.agent_id),
                        agent_id: Some(enrollment.agent_id),
                    }) {
                        error!("Failed to send enrollment success event: {}", e);
                    }
                    // Wait for Finish before starting runtime
                    return true;
                }
                Err(e) => {
                    warn!("GUI enrollment failed: {}", e);
                    if let Err(e2) = events.send(AgentEvent::EnrollmentResult {
                        success: false,
                        message: format!("Échec : {}", e),
                        agent_id: None,
                    }) {
                        error!("Failed to send enrollment failure event: {}", e2);
                    }
                    // Continue loop -- user can retry
                }
            }
        }
        EnrollmentCommand::SubmitQr {
            payload: qr_data,
            admin_password,
        } => {
            info!("GUI enrollment: received QR data");
            // QR payload is JSON with { server_url, token, ... }
            if let Ok(payload) = serde_json::from_str::<serde_json::Value>(&qr_data) {
                if let Some(token) = payload
                    .get("enrollment_token")
                    .or_else(|| payload.get("token"))
                    .and_then(|v| v.as_str())
                {
                    config.enrollment_token = Some(token.to_string());
                    if let Some(url) = payload.get("server_url").and_then(|v| v.as_str()) {
                        // Validate server URL to prevent phishing via malicious QR codes.
                        // Must be HTTPS, no embedded credentials, no special chars,
                        // and must have a valid hostname.
                        let url_valid = url.starts_with("https://")
                            && !url.contains('@')
                            && !url.contains(' ')
                            && !url.contains('\\')
                            && url.parse::<url::Url>().is_ok_and(|u| {
                                u.scheme() == "https"
                                    && u.host_str().is_some_and(|h| {
                                        !h.is_empty()
                                            && h != "localhost"
                                            && !h.starts_with("127.")
                                            && !h.starts_with("[::1]")
                                    })
                                    && u.username().is_empty()
                                    && u.password().is_none()
                            });
                        if url_valid {
                            config.server_url = url.to_string();
                        } else {
                            warn!(
                                "Rejected invalid server_url from QR code: must be valid HTTPS URL without credentials or loopback"
                            );
                        }
                    }
                }
            } else {
                // Treat raw QR data as token
                config.enrollment_token = Some(qr_data);
            }

            let result = enroll_with_config(config, admin_password.clone()).await;
            if let Some(event) = admin_password_event(result.is_ok(), admin_password.as_deref()) {
                let _ = events.send(event);
            }
            if let Some(mut pw) = admin_password {
                zeroize::Zeroize::zeroize(&mut pw);
            }
            match result {
                Ok(enrollment) => {
                    config.agent_id = Some(enrollment.agent_id.clone());
                    config.organization_id = Some(enrollment.organization_id.clone());
                    config.client_certificate = Some(enrollment.client_certificate);
                    config.client_key = Some(enrollment.client_key);
                    if let Err(e) = events.send(AgentEvent::EnrollmentResult {
                        success: true,
                        message: format!("Agent enrôlé avec succès.\nID : {}", enrollment.agent_id),
                        agent_id: Some(enrollment.agent_id),
                    }) {
                        error!("Failed to send QR enrollment success event: {}", e);
                    }
                    return true;
                }
                Err(e) => {
                    if let Err(e2) = events.send(AgentEvent::EnrollmentResult {
                        success: false,
                        message: format!("Échec : {}", e),
                        agent_id: None,
                    }) {
                        error!("Failed to send QR enrollment failure event: {}", e2);
                    }
                }
            }
        }
        EnrollmentCommand::SetupStandalone { .. }
        | EnrollmentCommand::Cancel
        | EnrollmentCommand::Finish => {}
    }
    false
}

#[cfg(feature = "gui")]
async fn enroll_with_config(
    config: &AgentConfig,
    admin_password: Option<String>,
) -> Result<EnrollmentResult, String> {
    use agent_storage::{Database, DatabaseConfig, KeyManager};
    use agent_sync::{CredentialsRepository, EnrollmentManager};

    let db_config = DatabaseConfig::default();
    let key_manager = KeyManager::new().map_err(|e| format!("KeyManager: {}", e))?;
    let db = Database::open(db_config, &key_manager).map_err(|e| format!("DB: {}", e))?;
    let enrollment_manager = EnrollmentManager::new(config, &db);

    let token = config
        .enrollment_token
        .as_ref()
        .ok_or_else(|| "No enrollment token".to_string())?;

    let creds = enrollment_manager
        .enroll(token, admin_password)
        .await
        .map_err(|e| e.to_string())?;

    // Store credentials to DB (enroll() doesn't do this, only ensure_enrolled() does)
    let credentials_repo = CredentialsRepository::new(&db);
    credentials_repo
        .store(&creds)
        .await
        .map_err(|e| format!("Failed to store credentials: {}", e))?;

    Ok(EnrollmentResult {
        agent_id: creds.agent_id.to_string(),
        organization_id: creds.organization_id.to_string(),
        client_certificate: creds.client_certificate,
        client_key: creds.client_private_key,
    })
}

/// A standalone agent's way onto a platform without leaving the window:
/// the wizard's token goes through the usual enrollment, and on success the
/// standalone flag is cleared so the next start comes up connected. The
/// running instance keeps protecting locally until then.
#[cfg(feature = "gui")]
async fn listen_for_platform_connection(
    rx: std::sync::mpsc::Receiver<agent_gui::enrollment::EnrollmentCommand>,
    mut config: AgentConfig,
    events: std::sync::mpsc::Sender<agent_gui::events::AgentEvent>,
) {
    use agent_gui::dto::GuiNotification;
    use agent_gui::enrollment::EnrollmentCommand;
    use agent_gui::events::AgentEvent;

    loop {
        let cmd = match rx.try_recv() {
            Ok(cmd) => cmd,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
        };
        match cmd {
            cmd @ (EnrollmentCommand::SubmitEnrollment { .. }
            | EnrollmentCommand::SubmitQr { .. }) => {
                info!("Standalone agent: platform connection requested from the GUI");
                if !process_enrollment_submission(cmd, &mut config, &events).await {
                    continue;
                }
                match AgentConfig::persist_standalone(false) {
                    Ok(path) => {
                        info!(
                            "Platform connection saved to {}; active at the next start",
                            path.display()
                        );
                        let mut message = format!(
                            "Agent enrôlé avec succès.\nID : {}\nLa synchronisation démarre au \
                             prochain lancement de l'agent ; d'ici là, la protection locale \
                             continue.",
                            config.agent_id.as_deref().unwrap_or("?")
                        );
                        if standalone_forced_by_env() {
                            warn!(
                                "SENTINEL_STANDALONE is set: it overrides the file at the next start"
                            );
                            message.push_str(
                                "\nAttention : la variable d'environnement SENTINEL_STANDALONE \
                                 force le mode autonome. Retirez-la avant de redémarrer.",
                            );
                        }
                        let _ = events.send(AgentEvent::EnrollmentResult {
                            success: true,
                            message,
                            agent_id: config.agent_id.clone(),
                        });
                        let _ = events.send(AgentEvent::Notification {
                            notification: GuiNotification::info(
                                "Plateforme connectée",
                                "Redémarrez l'agent pour activer la synchronisation avec la \
                                 plateforme.",
                            ),
                        });
                    }
                    Err(e) => {
                        warn!(
                            "Enrolled, but the standalone flag could not be cleared: {}",
                            e
                        );
                        let _ = events.send(AgentEvent::EnrollmentResult {
                            success: false,
                            message: format!(
                                "Enrôlement effectué, mais le mode autonome n'a pas pu être \
                                 désactivé : {}. Lancez `sentinel-agent standalone --disable`.",
                                e
                            ),
                            agent_id: config.agent_id.clone(),
                        });
                    }
                }
            }
            EnrollmentCommand::SetupStandalone { .. }
            | EnrollmentCommand::Cancel
            | EnrollmentCommand::Finish => {}
        }
    }
}

/// Wait for the user to click "Continuer" after successful enrollment.
#[cfg(feature = "gui")]
async fn wait_for_finish(rx: &std::sync::mpsc::Receiver<agent_gui::enrollment::EnrollmentCommand>) {
    loop {
        match rx.try_recv() {
            Ok(agent_gui::enrollment::EnrollmentCommand::Finish)
            | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            Ok(_) => {}
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
}

/// Parse a JSON (or free-text) response from the LLM risk analysis prompt.
///
/// Returns `(suggested_probability, suggested_impact, analysis, mitigation_suggestions)`.
#[cfg(all(feature = "gui", feature = "llm"))]
fn parse_risk_analysis_response(text: &str) -> (Option<u8>, Option<u8>, String, Vec<String>) {
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct RawRiskAnalysis {
        suggested_probability: Option<u8>,
        suggested_impact: Option<u8>,
        analysis: String,
        mitigation_suggestions: Vec<String>,
    }

    // Strategy 1: direct JSON
    if let Ok(raw) = serde_json::from_str::<RawRiskAnalysis>(text) {
        return (
            raw.suggested_probability.map(|v| v.clamp(1, 5)),
            raw.suggested_impact.map(|v| v.clamp(1, 5)),
            if raw.analysis.is_empty() {
                text.to_string()
            } else {
                raw.analysis
            },
            raw.mitigation_suggestions,
        );
    }

    // Strategy 2: extract JSON block from surrounding text
    if let Some(start) = text.find('{')
        && let Some(end) = text.rfind('}')
        && end > start
    {
        let json_block = &text[start..=end];
        if let Ok(raw) = serde_json::from_str::<RawRiskAnalysis>(json_block) {
            return (
                raw.suggested_probability.map(|v| v.clamp(1, 5)),
                raw.suggested_impact.map(|v| v.clamp(1, 5)),
                if raw.analysis.is_empty() {
                    text.to_string()
                } else {
                    raw.analysis
                },
                raw.mitigation_suggestions,
            );
        }
    }

    // Strategy 3: fallback — use the raw text as the analysis
    (None, None, text.to_string(), vec![])
}

/// Set up Ctrl+C handler for graceful shutdown.
fn ctrlc_handler(shutdown: agent_core::ShutdownSignal) {
    if let Err(e) = ctrlc::handle(move || {
        info!("Received Ctrl+C, initiating shutdown...");
        shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
    }) {
        warn!(
            "Failed to set Ctrl+C handler: {}. Agent may not shut down gracefully on signal.",
            e
        );
    }
}

/// Show enrollment dialog to get token from user.
///
/// Delegates to [`agent_common::process::show_enrollment_dialog`].
fn show_enrollment_dialog() -> Option<String> {
    agent_common::process::show_enrollment_dialog()
}

/// Show error dialog.
#[cfg(target_os = "macos")]
fn show_error_dialog(title: &str, message: &str) {
    use agent_common::process::silent_command;

    // Sanitize inputs for AppleScript: escape backslashes, quotes, and ampersands
    fn sanitize_applescript(s: &str) -> String {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('&', "and")
    }

    let script = format!(
        r#"display dialog "{}" with title "{}" buttons {{"OK"}} default button "OK" with icon stop"#,
        sanitize_applescript(message),
        sanitize_applescript(title)
    );

    let _ = silent_command("osascript").arg("-e").arg(script).output();
}

#[cfg(target_os = "windows")]
fn show_error_dialog(title: &str, message: &str) {
    use agent_common::process::silent_command;

    // Sanitize inputs for PowerShell: escape single quotes and backticks
    fn sanitize_powershell(s: &str) -> String {
        s.replace('\'', "''").replace('`', "``").replace('$', "`$")
    }

    let script = format!(
        r#"Add-Type -AssemblyName PresentationFramework; [System.Windows.MessageBox]::Show('{}', '{}', 'OK', 'Error')"#,
        sanitize_powershell(message),
        sanitize_powershell(title)
    );

    let _ = silent_command("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn show_error_dialog(title: &str, message: &str) {
    use agent_common::process::silent_command;

    // Try zenity
    let _ = silent_command("zenity")
        .args([
            "--error",
            &format!("--title={}", title),
            &format!("--text={}", message),
        ])
        .output();
}

/// Wrapper module for ctrlc since we can't add it as a dependency easily
mod ctrlc {
    use std::sync::atomic::{AtomicBool, Ordering};

    static HANDLER_SET: AtomicBool = AtomicBool::new(false);

    #[cfg(windows)]
    static SHUTDOWN_FLAG: AtomicBool = AtomicBool::new(false);

    #[cfg(windows)]
    static HANDLER_CALLBACK: std::sync::OnceLock<Box<dyn Fn() + Send + Sync + 'static>> =
        std::sync::OnceLock::new();

    pub fn handle<F>(handler: F) -> Result<(), &'static str>
    where
        F: Fn() + Send + Sync + 'static,
    {
        if HANDLER_SET.swap(true, Ordering::SeqCst) {
            return Err("Handler already set");
        }

        #[cfg(unix)]
        {
            use std::thread;
            thread::spawn(move || {
                let mut signals = match signal_hook::iterator::Signals::new([
                    signal_hook::consts::SIGINT,
                    signal_hook::consts::SIGTERM,
                    signal_hook::consts::SIGHUP,
                ]) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(
                            "Failed to create signal iterator: {}. Signal handling disabled.",
                            e
                        );
                        return;
                    }
                };

                if let Some(sig) = signals.forever().next() {
                    match sig {
                        signal_hook::consts::SIGINT => {
                            tracing::info!(
                                "Received SIGINT (Ctrl+C), initiating graceful shutdown..."
                            );
                        }
                        signal_hook::consts::SIGTERM => {
                            tracing::info!("Received SIGTERM, initiating graceful shutdown...");
                        }
                        signal_hook::consts::SIGHUP => {
                            tracing::info!("Received SIGHUP, initiating graceful shutdown...");
                        }
                        _ => {
                            tracing::info!(
                                "Received signal {}, initiating graceful shutdown...",
                                sig
                            );
                        }
                    }
                    handler();
                }
            });
        }

        #[cfg(windows)]
        {
            use windows::Win32::System::Console::SetConsoleCtrlHandler;

            // Store the handler in a thread-safe way using OnceLock (no UB)
            let _ = HANDLER_CALLBACK.set(Box::new(handler));

            // Console control handler function
            unsafe extern "system" fn console_handler(ctrl_type: u32) -> windows::core::BOOL {
                // CTRL_C_EVENT = 0, CTRL_BREAK_EVENT = 1, CTRL_CLOSE_EVENT = 2
                // CTRL_LOGOFF_EVENT = 5, CTRL_SHUTDOWN_EVENT = 6
                if ctrl_type <= 2 || ctrl_type == 5 || ctrl_type == 6 {
                    SHUTDOWN_FLAG.store(true, Ordering::SeqCst);

                    // Trigger the callback if it exists (safe: OnceLock is Sync)
                    if let Some(callback) = HANDLER_CALLBACK.get() {
                        callback();
                    }

                    return true.into(); // TRUE - we handled it
                }
                false.into() // FALSE - pass to next handler
            }

            unsafe {
                if SetConsoleCtrlHandler(Some(console_handler), true).is_err() {
                    tracing::warn!("Failed to set Windows console control handler.");
                }
            }
        }

        Ok(())
    }
}

/// Show a fatal error message box on Windows for GUI mode.
#[cfg(windows)]
fn show_fatal_error(message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SYSTEMMODAL, MessageBoxW,
    };
    use windows::core::HSTRING;

    let title = HSTRING::from("Sentinel Agent Error");
    let msg = HSTRING::from(message);

    unsafe {
        MessageBoxW(None, &msg, &title, MB_OK | MB_ICONERROR | MB_SYSTEMMODAL);
    }
}

/// Detect Windows Server editions (no desktop experience / no GPU).
///
/// Uses the Win32 `VerifyVersionInfoW` + `GetProductInfo` to check whether the
/// OS is a Server or Domain Controller SKU.  Falls back to PowerShell and then
/// `wmic` if the primary method fails.
#[cfg(all(target_os = "windows", feature = "gui"))]
fn is_windows_server() -> bool {
    // Method 1: Win32 API — VerProductType via registry (most reliable, no process spawn)
    if let Some(result) = is_windows_server_via_registry() {
        return result;
    }

    // Method 2: PowerShell (works on all modern Windows Server)
    if let Some(result) = is_windows_server_via_powershell() {
        return result;
    }

    // Method 3: Legacy wmic fallback
    if let Some(result) = is_windows_server_via_wmic() {
        return result;
    }

    false // Can't determine — assume workstation
}

/// Check via registry key (fastest, no subprocess).
#[cfg(all(target_os = "windows", feature = "gui"))]
fn is_windows_server_via_registry() -> Option<bool> {
    use std::process::Command;
    // NT CurrentVersion\InstallationType: "Server" | "Server Core" | "Client"
    let output = Command::new("reg")
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "/v",
            "InstallationType",
        ])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.contains("Server") {
        Some(true)
    } else if stdout.contains("Client") {
        Some(false)
    } else {
        None
    }
}

/// Check via PowerShell (reliable on modern systems).
#[cfg(all(target_os = "windows", feature = "gui"))]
fn is_windows_server_via_powershell() -> Option<bool> {
    let output = agent_common::process::silent_command("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance Win32_OperatingSystem).ProductType",
        ])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // ProductType: 1=Workstation, 2=DomainController, 3=Server
    match stdout.as_str() {
        "2" | "3" => Some(true),
        "1" => Some(false),
        _ => None,
    }
}

/// Legacy fallback via wmic (deprecated but still present on older systems).
#[cfg(all(target_os = "windows", feature = "gui"))]
fn is_windows_server_via_wmic() -> Option<bool> {
    use std::process::Command;
    let output = Command::new("wmic")
        .args(["os", "get", "ProductType", "/value"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.contains("ProductType=2") || stdout.contains("ProductType=3") {
        Some(true)
    } else if stdout.contains("ProductType=1") {
        Some(false)
    } else {
        None
    }
}

// ============================================================================
// Display / GPU availability check
// ============================================================================

/// Check whether the system has a usable display and GPU for the egui GUI.
///
/// On Windows Server Core or headless VMs without GPU drivers, OpenGL is
/// unavailable.  egui_glow requires OpenGL 2.0+ and will call
/// `process::exit()` if it fails — which bypasses `catch_unwind`.
/// This check prevents launching the GUI in those environments.
#[cfg(all(target_os = "windows", feature = "gui"))]
fn has_usable_display() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics;
    use windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN;

    // Quick test: if there are no display monitors, there is no point.
    let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    if screen_width == 0 {
        info!("No display detected (SM_CXSCREEN = 0)");
        return false;
    }

    // Check if a basic OpenGL context can be created by probing the
    // display driver via EnumDisplayDevices.  If the primary device
    // has no driver string, the system is running the Basic Display
    // Adapter (no real GPU) which cannot provide OpenGL 2.0+.
    let has_gpu = check_display_driver();
    if !has_gpu {
        info!("No GPU driver detected (Basic Display Adapter only)");
        return false;
    }

    true
}

/// Check whether the primary display device has a real GPU driver.
#[cfg(all(target_os = "windows", feature = "gui"))]
fn check_display_driver() -> bool {
    use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};

    unsafe {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..std::mem::zeroed()
        };

        // Enumerate the primary display device (index 0)
        if EnumDisplayDevicesW(None, 0, &mut device, 0).as_bool() {
            let name = String::from_utf16_lossy(&device.DeviceString);
            let name = name.trim_end_matches('\0').trim();
            // "Microsoft Basic Display Adapter" or empty → no real GPU
            if name.is_empty() || name.contains("Basic Display") || name.contains("Remote Desktop")
            {
                return false;
            }
        }
    }
    true
}

// ============================================================================
// Single-instance protection via Windows named mutexes
// ============================================================================

/// Name of the global mutex that protects the agent runtime.
/// Whichever process (service or GUI) acquires it first owns the runtime loop.
#[cfg(target_os = "windows")]
const RUNTIME_MUTEX_NAME: &str = "Global\\SentinelAgentRuntime";

/// Name of the local mutex that prevents multiple GUI instances per session.
#[cfg(all(target_os = "windows", feature = "gui"))]
const GUI_MUTEX_NAME: &str = "Local\\SentinelAgentGUI";

/// Check whether the runtime mutex is already held by another process
/// (typically the Windows service). Returns `true` if another process owns it.
#[cfg(all(target_os = "windows", feature = "gui"))]
fn is_runtime_mutex_held() -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;

    let name = HSTRING::from(RUNTIME_MUTEX_NAME);
    unsafe {
        let handle: windows::core::Result<HANDLE> = CreateMutexW(None, false, &name);
        match handle {
            Ok(h) => {
                let already = windows::Win32::Foundation::GetLastError() == ERROR_ALREADY_EXISTS;
                // We opened a handle — close it immediately; we only wanted to probe.
                let _ = CloseHandle(h);
                already
            }
            Err(_) => {
                // Could not open the mutex — treat as held (conservative).
                true
            }
        }
    }
}

/// Try to acquire the runtime mutex. Returns the handle on success (caller
/// must keep it alive for the process lifetime). Returns `None` if another
/// process already owns it.
#[cfg(target_os = "windows")]
fn try_acquire_runtime_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;

    let name = HSTRING::from(RUNTIME_MUTEX_NAME);
    unsafe {
        match CreateMutexW(None, true, &name) {
            Ok(h) => {
                if windows::Win32::Foundation::GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = windows::Win32::Foundation::CloseHandle(h);
                    None // Another process already owns it.
                } else {
                    Some(h) // We now own the mutex.
                }
            }
            Err(_) => None,
        }
    }
}

/// Try to acquire the GUI single-instance mutex. Returns `None` if another
/// GUI is already running in this user session.
#[cfg(all(target_os = "windows", feature = "gui"))]
fn try_acquire_gui_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;

    let name = HSTRING::from(GUI_MUTEX_NAME);
    unsafe {
        match CreateMutexW(None, true, &name) {
            Ok(h) => {
                if windows::Win32::Foundation::GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = windows::Win32::Foundation::CloseHandle(h);
                    None
                } else {
                    Some(h)
                }
            }
            Err(_) => None,
        }
    }
}
