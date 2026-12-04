//! Logging shared by the GUI and CLI. Never records pairing PINs.
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
    sync::Arc,
};
use tracing_subscriber::EnvFilter;

/// Keeps a session log alive and exposes its location for support.
pub struct Logging {
    pub path: Option<PathBuf>,
}

/// Write structured key/value events to a per-process log instead of a hidden console.
pub fn init() -> Logging {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        .join("JoyPair")
        .join("logs");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let path = base.join(format!("joypair-{stamp}-{}.log", std::process::id()));
    let file = fs::create_dir_all(&base).and_then(|_| File::create(&path));
    // An empty RUST_LOG parses successfully as an OFF filter, not an error.
    let raw_filter = std::env::var("RUST_LOG").unwrap_or_default();
    let filter_text = if raw_filter.trim().is_empty() {
        "joypair=info (default)".to_string()
    } else {
        format!("{raw_filter} (RUST_LOG)")
    };
    let filter = EnvFilter::try_new(raw_filter.trim())
        .ok()
        .filter(|_| !raw_filter.trim().is_empty())
        .unwrap_or_else(|| EnvFilter::new("joypair=info"));
    match file {
        Ok(file) => {
            let file = Arc::new(file);
            // Write one plain header before tracing is installed. A restrictive
            // RUST_LOG must not leave a zero-byte log with no explanation.
            let _ = writeln!(
                &*file,
                "JoyPair {} starting; pid={}; filter={filter_text}",
                env!("CARGO_PKG_VERSION"),
                std::process::id()
            );
            if let Err(error) = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(Arc::clone(&file))
                .try_init()
            {
                // Tracing cannot report its own installation failure reliably.
                let message = format!("Could not install session logging subscriber: {error}");
                eprintln!("{message}");
                let _ = writeln!(&*file, "{message}");
                return Logging { path: None };
            }
            tracing::info!(log_path = %path.display(), "Session logging initialized");
            Logging { path: Some(path) }
        }
        Err(error) => {
            if let Err(install_error) = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .try_init()
            {
                eprintln!("Could not install stderr logging subscriber: {install_error}");
                eprintln!("Could not create session log: {error}");
            } else {
                tracing::warn!(%error, "Could not create session log");
            }
            Logging { path: None }
        }
    }
}
