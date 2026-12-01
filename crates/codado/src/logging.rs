//! tracing setup. `RUST_LOG` overrides the default level everywhere.

use crate::fmt;
use std::io::{self, IsTerminal};
use tracing::Metadata;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogMode {
    /// Daily rolling `daemon.*.log` in the log dir, plus stderr when it is a terminal.
    Daemon,
    /// Daily rolling `tui.*.log`; never the terminal, which the UI owns.
    Tui,
    /// Warnings to stderr (headless and management commands).
    Cli,
}

/// Keeps the non-blocking file writer alive; dropping it flushes pending log lines.
pub struct LogGuard {
    _file: Option<WorkerGuard>,
}

fn filter(default: &str) -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default))
}

fn file_appender(prefix: &str) -> Result<RollingFileAppender, String> {
    // Owner-only, like the data directory it lives in (which may not exist yet: logging starts
    // before the daemon does).
    let data = codado_core::paths::data_dir();
    codado_core::paths::ensure_private_dir(&data).map_err(|e| format!("cannot create {}: {e}", data.display()))?;
    let dir = codado_core::paths::log_dir();
    codado_core::paths::ensure_private_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(prefix)
        .filename_suffix("log")
        .max_log_files(14)
        .build(&dir)
        .map_err(|e| format!("cannot open a log file in {}: {e}", dir.display()))
}

/// A log sink that cannot carry control characters.
///
/// Log fields hold text from the daemon, a provider or a tool, and a terminal (or whoever reads
/// the log file with `cat` or `type`) acts on control characters instead of printing them.
/// `tracing-subscriber` escapes them in the message and in `dyn Error` fields only; a field
/// logged with `%` or `?` is written as is. This wrapper closes the gap for every field kind and
/// every crate: it escapes whatever the formatter produced, the same way the runner escapes
/// untrusted output (`fmt::sanitize_text`, which keeps newline and tab). It is why every layer
/// below runs with `with_ansi(false)`: styling escapes of the layer itself could not be told
/// from escapes in a value.
///
/// A formatter writes one event per call, so a multi-byte character is never split here.
#[derive(Clone)]
struct EscapingMakeWriter<M>(M);

struct EscapingWriter<W>(W);

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for EscapingMakeWriter<M> {
    type Writer = EscapingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        EscapingWriter(self.0.make_writer())
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Self::Writer {
        EscapingWriter(self.0.make_writer_for(meta))
    }
}

impl<W: io::Write> io::Write for EscapingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        self.0.write_all(fmt::sanitize_text(&text).as_bytes())?;
        // The whole input counts as consumed: the escaped form may be longer than it.
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The subscriber of the headless and management commands: plain text on `writer`, control
/// characters escaped (see [`EscapingMakeWriter`]).
///
/// Logged values never include credentials: provider URLs are redacted at the source
/// (`codado-provider`) and no type that holds a key or token is formatted into a log line.
fn cli_subscriber<W>(writer: W, filter: EnvFilter) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(EscapingMakeWriter(writer))
        .with_ansi(false)
        .with_target(false)
        .without_time()
        .finish()
}

pub fn init(mode: LogMode) -> LogGuard {
    if mode == LogMode::Cli {
        let _ = cli_subscriber(io::stderr, filter("warn")).try_init();
        return LogGuard { _file: None };
    }

    let prefix = if mode == LogMode::Daemon { "daemon" } else { "tui" };
    let (file_layer, guard) = match file_appender(prefix) {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = tracing_subscriber::fmt::layer().with_writer(EscapingMakeWriter(writer)).with_ansi(false);
            (Some(layer), Some(guard))
        }
        Err(e) => {
            if mode == LogMode::Daemon || io::stderr().is_terminal() {
                eprintln!("codado: logging to file disabled: {}", fmt::sanitize_text(&e));
            }
            (None, None)
        }
    };
    let stderr_layer = (mode == LogMode::Daemon && io::stderr().is_terminal())
        .then(|| tracing_subscriber::fmt::layer().with_writer(EscapingMakeWriter(io::stderr)).with_ansi(false));
    let _ = tracing_subscriber::registry().with(filter("info")).with(file_layer).with(stderr_layer).try_init();
    LogGuard { _file: guard }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Buf {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// Every way a value can reach a log line: the message, a `%` field, a `?` field, a plain
    /// string field and an error field.
    #[test]
    fn control_characters_in_logged_values_never_reach_the_sink() {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = cli_subscriber(move || writer.clone(), EnvFilter::new("warn"));
        tracing::subscriber::with_default(subscriber, || {
            let hostile = "from the daemon \u{1b}]0;owned\u{7} \u{9b}31m \u{202e}gnp.exe\r";
            let error = io::Error::other(hostile);
            tracing::warn!("message: {hostile}");
            tracing::warn!(shown = %hostile, "display field");
            tracing::warn!(debugged = ?hostile, "debug field");
            tracing::warn!(plain = hostile, "str field");
            tracing::warn!(error = &error as &(dyn std::error::Error + 'static), "error field");
        });
        let out = buf.text();
        for marker in ["message:", "display field", "debug field", "str field", "error field"] {
            assert!(out.contains(marker), "{marker} missing from {out:?}");
        }
        let raw: Vec<char> = out.chars().filter(|&c| (c.is_control() && c != '\n') || c == '\u{202e}').collect();
        assert!(raw.is_empty(), "raw control characters {raw:?} in {out:?}");
        assert!(out.contains("\\x1b]0;owned\\x07"), "the escape is shown instead: {out:?}");
    }

    #[test]
    fn plain_log_lines_are_written_unchanged() {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = cli_subscriber(move || writer.clone(), EnvFilter::new("warn"));
        tracing::subscriber::with_default(subscriber, || tracing::warn!(session = %"ses_1", "résumé ✓ 日本語"));
        let out = buf.text();
        assert!(out.contains("résumé ✓ 日本語") && out.contains("session=ses_1") && out.ends_with('\n'), "{out:?}");
        assert!(!out.contains('\\') && !out.contains('\u{1b}'), "plain text is not escaped: {out:?}");
    }
}
