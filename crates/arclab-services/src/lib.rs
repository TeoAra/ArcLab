//! The console's system services that do not involve the graphics card: the game runtime
//! (`xgameruntime.dll`: task queues and async blocks, the user, the system, the package,
//! storage, saves, networking, the store, system dialogs, speech, display), the console's
//! drives over host folders, the title's life cycle, and the module functions that let the
//! title find them.
//!
//! Ported from the VIctory projects' `victory-hle` crate (GPL-3.0-or-later), as decided for
//! ArcLab's milestone 2: these parts do not depend on the graphics card, so ArcLab takes them
//! as they are and rebuilds only the graphics side for the Arc B580. Each file names its
//! source; `CREDITS.md` lists the projects. ArcLab's changes: the graphics side's hooks are
//! stubs (`gpu`), the loader's are ArcLab's (`loader`), and the console model defaults to
//! the Series S (`console`).

#![allow(clippy::all)]

pub mod console;
pub mod formats;
pub mod gpu;
mod host;
pub mod loader;
pub mod modules;
mod registry;
pub mod runtime;

pub use host::{HostPolicy, ImportSymbol};
pub use registry::{HleExport, HleModule, registry};

/// The address of the services' function for `name` imported from `dll` (lower case), if
/// they serve it.
pub fn provided(dll: &str, name: &str) -> Option<usize> {
    registry::lookup(dll, name)
}
