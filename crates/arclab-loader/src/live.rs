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

    struct Live;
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

    impl Subscriber for Live {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::INFO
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

    let _ = tracing::subscriber::set_global_default(Live);
}
