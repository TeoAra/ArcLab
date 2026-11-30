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
