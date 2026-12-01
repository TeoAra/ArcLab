//! Loads a title's executable into this process and runs it under ArcLab's control.
//!
//! Milestone 1 ("load"): the image is mapped at its preferred base (or relocated), its
//! unwind data registered, its imports bound, its thread-local storage set up, and its TLS
//! callbacks and entry point run on a thread of their own. Every import goes through a
//! policy ([`policy`]): the C and C++ runtime is bound to the PC's own copy, Windows core
//! functions are forwarded through a logging thunk ([`thunk`]), a few are emulated
//! ([`emulate`]) and everything else is reported as missing. [`run`] writes down the order
//! of the title's first calls and how the run ended.
//!
//! The title runs inside this process: nothing here isolates it. The policy keeps it from
//! writing files, starting threads, reaching the network or ending this process.

use std::fmt;

pub mod asserts;
pub mod bind;
pub mod console_cpu;
pub mod cxx;
pub mod emulate;
pub mod live;
pub mod map;
pub mod output;
pub mod policy;
pub mod reloc;
pub mod run;
pub mod thunk;
pub mod title_dll;
pub mod tls;
pub mod tls_dll;
pub mod trace;
pub mod videos;

#[cfg(test)]
mod tests;

/// What went wrong loading a title.
#[derive(Debug)]
pub enum LoadError {
    /// The executable could not be read.
    Image(arclab_image::ImageError),
    /// A Windows call failed (`what`, and its last error).
    System { what: &'static str, error: u32 },
    /// A relocation of a kind this loader does not apply, or out of the image.
    Relocation { rva: u32, kind: u16 },
    /// The image does not fit what the loader expects.
    Layout(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Image(e) => write!(f, "{e}"),
            LoadError::System { what, error } => write!(f, "could not {what} (Windows error {error})"),
            LoadError::Relocation { rva, kind } => write!(f, "relocation of kind {kind} at RVA {rva:#x}"),
            LoadError::Layout(what) => write!(f, "unexpected image layout: {what}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<arclab_image::ImageError> for LoadError {
    fn from(e: arclab_image::ImageError) -> Self {
        LoadError::Image(e)
    }
}

/// The last Windows error as a [`LoadError`].
pub(crate) fn system(what: &'static str) -> LoadError {
    // SAFETY: reads the calling thread's last error.
    LoadError::System {
        what,
        error: unsafe { windows_sys::Win32::Foundation::GetLastError() },
    }
}
