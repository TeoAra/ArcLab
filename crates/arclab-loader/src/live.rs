//! The live trace: lines written to a file as things happen, flushed at once, so that a
//! process that dies without warning (heap corruption is a fail-fast) still leaves them.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

static FILE: Mutex<Option<(File, Instant)>> = Mutex::new(None);

/// Starts the live trace at `path` (replacing the file).
pub fn open(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = File::create(path)?;
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some((file, Instant::now()));
    Ok(())
}

/// Writes one line, with the time since the trace started (nothing if it is not open, or
/// if another thread is writing: the trace never blocks the title).
pub fn line(text: &str) {
    if let Ok(mut guard) = FILE.try_lock()
        && let Some((file, start)) = guard.as_mut()
    {
        let _ = writeln!(file, "{:>9.3} {text}", start.elapsed().as_secs_f64());
        let _ = file.flush();
    }
}

/// Writes one line of raw bytes, without allocating (for exception handlers).
pub fn raw(bytes: &[u8]) {
    if let Ok(mut guard) = FILE.try_lock()
        && let Some((file, _)) = guard.as_mut()
    {
        let _ = file.write_all(bytes);
        let _ = file.write_all(b"\n");
        let _ = file.flush();
    }
}

/// Sends the services' `tracing` messages (info, warnings, errors) to the live trace (once).
pub fn install_tracing() {
    use std::fmt::Write as _;
    use tracing::field::{Field, Visit};
    use tracing::{Event, Metadata, Subscriber, span};

    struct Text(String);

    impl Visit for Text {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                let _ = write!(self.0, "{value:?} ");
            } else {
                let _ = write!(self.0, "{}={value:?} ", field.name());
            }
        }
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "message" {
                let _ = write!(self.0, "{value} ");
            } else {
                let _ = write!(self.0, "{}={value} ", field.name());
            }
        }
    }

    struct Live {
        all: tracing::Level,
        some: Vec<(String, tracing::Level)>,
    }

    impl Subscriber for Live {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            let target = metadata.target();
            let level = self
                .some
                .iter()
                .find(|(prefix, _)| target.starts_with(prefix.as_str()))
                .map_or(self.all, |(_, level)| *level);
            *metadata.level() <= level
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut text = Text(String::new());
            event.record(&mut text);
            line(&format!(
                "{} {}: {}",
                event.metadata().level(),
                event.metadata().target(),
                text.0.trim_end()
            ));
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }

    let (all, some) = levels_from(&std::env::var("ARCLAB_LOG").unwrap_or_default());
    let _ = tracing::subscriber::set_global_default(Live { all, some });
}

/// What the live trace takes (`ARCLAB_LOG`), comma-separated: a level for every target
/// (`debug`), and levels for the targets that start with a path
/// (`arclab_services::modules::files=debug`), the longest path first. Info and above when
/// unset; what does not read as a level is left out.
fn levels_from(text: &str) -> (tracing::Level, Vec<(String, tracing::Level)>) {
    let mut all = tracing::Level::INFO;
    let mut some = Vec::new();
    for item in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match item.split_once('=') {
            Some((target, level)) => {
                if let Ok(level) = level.trim().parse() {
                    some.push((target.trim().to_string(), level));
                }
            }
            None => {
                if let Ok(level) = item.parse() {
                    all = level;
                }
            }
        }
    }
    some.sort_by_key(|(prefix, _)| std::cmp::Reverse(prefix.len()));
    (all, some)
}

#[cfg(test)]
mod tests {
    use tracing::Level;

    use super::levels_from;

    #[test]
    fn log_levels_read_as_written() {
        assert_eq!(levels_from(""), (Level::INFO, vec![]));
        assert_eq!(levels_from("debug"), (Level::DEBUG, vec![]));
        assert_eq!(
            levels_from("warn, a::b=trace, a=debug, c=nonsense, nonsense"),
            (
                Level::WARN,
                vec![
                    ("a::b".to_string(), Level::TRACE),
                    ("a".to_string(), Level::DEBUG)
                ]
            )
        );
    }
}
