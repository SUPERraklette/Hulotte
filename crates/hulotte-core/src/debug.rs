//! The debug mode: `hulotte --debug` or HULOTTE_DEBUG=1.
//!
//! Every command, every event and each step of the backends goes to the
//! terminal and to a log file, with owly's and LocalSend's own traces
//! (`tracing`), so that a failure on someone else's machine can be read
//! afterwards.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static ENABLED: AtomicBool = AtomicBool::new(false);
static FILE: OnceLock<Mutex<File>> = OnceLock::new();

/// Whether the debug mode is on.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Where the log goes: ~/.cache/hulotte/debug.log.
pub fn log_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("hulotte")
        .join("debug.log")
}

/// Turns the debug mode on: the log file starts afresh, and the libraries'
/// traces (owly, LocalSend, rustls…) join ours. `filter` is a tracing
/// filter, such as "debug" or "owly_airdrop=trace,info".
pub fn init(filter: &str) {
    if ENABLED.swap(true, Ordering::Relaxed) {
        return;
    }
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(file) = File::create(&path) {
        let _ = FILE.set(Mutex::new(file));
    }
    let filter = tracing_subscriber::EnvFilter::try_new(filter)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(|| Tee)
        .try_init();
    log(&format!(
        "Hulotte {} — mode debug, journal dans {}",
        env!("CARGO_PKG_VERSION"),
        path.display()
    ));
}

/// One line of the log, when the debug mode is on.
pub fn log(line: &str) {
    if !enabled() {
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let stamp = format!(
        "{:02}:{:02}:{:02}.{:03}",
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60,
        now.subsec_millis()
    );
    let _ = Tee.write_all(format!("[{stamp} UTC] {line}\n").as_bytes());
}

/// `debug!("…", args)`: [`log`] with `format!`, evaluated only when on.
#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {
        if $crate::debug::enabled() {
            $crate::debug::log(&format!($($arg)*));
        }
    };
}

/// Writes to the terminal and to the log file.
struct Tee;

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        if let Some(file) = FILE.get()
            && let Ok(mut file) = file.lock()
        {
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = FILE.get()
            && let Ok(mut file) = file.lock()
        {
            let _ = file.flush();
        }
        Ok(())
    }
}
