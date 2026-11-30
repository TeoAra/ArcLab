//! What the services ask of the loader. ArcLab's loader (`arclab-loader`) fills these in
//! with [`set_hooks`] before the title runs; until then they do nothing.

use std::sync::OnceLock;

/// The loader's answers.
pub struct Hooks {
    /// Names an address as `module+offset` (the title as `title+offset`).
    pub locate: fn(usize) -> String,
    /// A line the title wrote to the debugger (`OutputDebugString`).
    pub note_title_output: fn(&str),
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// Sets the loader's answers (once).
pub fn set_hooks(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

pub fn locate(address: usize) -> String {
    HOOKS
        .get()
        .map_or_else(|| format!("{address:#x}"), |h| (h.locate)(address))
}

pub fn note_title_output(line: &str) {
    if let Some(h) = HOOKS.get() {
        (h.note_title_output)(line);
    }
}

/// ArcLab maps title images itself and tells them of thread starts and ends: there is no
/// Windows loader notice to turn off. `None` leaves the module to Windows.
pub fn disable_thread_calls(_module: usize) -> Option<bool> {
    None
}

/// The title's own unhandled-exception filter ran; ArcLab's run report records the
/// exception itself.
///
/// # Safety
/// `_info` is the system's exception pointers.
pub unsafe fn report_unhandled(_info: *const std::ffi::c_void) {}
