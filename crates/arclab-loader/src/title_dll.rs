//! The title's own libraries: DLLs in its folder that it imports or loads itself (its
//! ray-tracing structure builder `XboxBvhBuilder.dll`, the Bink video player, its HTTP
//! library, AMD's upscaler loader).
//!
//! They are console code like the title's executable, so ArcLab maps and binds them as it
//! does the executable, through the same rules, and the title's imports from them are bound
//! straight to their exports (data exports included). Their entry points run before the
//! title's, dependencies first; one the title loads itself later (`LoadLibrary`) runs when it
//! is loaded. The C++ runtime DLLs in the folder are not among them: the rules give the title
//! the PC's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use arclab_image::Image;

use crate::{bind, map};

/// A mapped library.
pub struct Library {
    /// Its file name, lower case.
    pub name: String,
    pub base: usize,
    exports: HashMap<String, usize>,
    ordinals: HashMap<u32, usize>,
    entry: Option<usize>,
    /// Its TLS callbacks (relocated).
    tls_callbacks: Vec<usize>,
}

/// The title's folder.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();
/// Where the modules carrying the libraries' TLS templates are written.
static TLS_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where to write the modules that carry the libraries' TLS templates.
pub fn set_tls_dir(dir: &Path) {
    let _ = TLS_DIR.set(dir.to_owned());
}
/// Every library mapped, by lower-case name: there before its imports are bound, so that two
/// libraries that import each other find each other.
static LIBRARIES: Mutex<Option<HashMap<String, Arc<Library>>>> = Mutex::new(None);
/// The libraries whose imports are bound, in that order (so dependencies first), and how many
/// of them have run their entry points.
static READY: Mutex<(Vec<Arc<Library>>, usize)> = Mutex::new((Vec::new(), 0));

/// Where the title's libraries are: its folder.
pub fn set_folder(dir: &Path) {
    let _ = FOLDER.set(dir.to_owned());
}

fn known(name: &str) -> Option<Arc<Library>> {
    LIBRARIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(name)
        .cloned()
}

/// The address of `function` (a name, or `#n` for an ordinal) of the title's library `module`
/// (lower case, with `.dll`), mapping the library if it is not yet: `None` if `module` is no
/// library in the title's folder, or has no such export.
pub fn export(module: &str, function: &str) -> Option<usize> {
    let library = match load(module) {
        Ok(Some(l)) => l,
        Ok(None) => return None,
        Err(e) => {
            tracing::error!(module, error = e, "a library of the title's could not be mapped");
            return None;
        }
    };
    let found = lookup(&library, function);
    if found.is_none() {
        tracing::warn!(
            module,
            function,
            "the title imports what its library does not export"
        );
    }
    found
}

/// The export `symbol` (a name, or `#n` for an ordinal) of `library`.
fn lookup(library: &Library, symbol: &str) -> Option<usize> {
    match symbol.strip_prefix('#') {
        Some(n) => n
            .parse()
            .ok()
            .and_then(|n: u32| library.ordinals.get(&n).copied()),
        None => library.exports.get(symbol).copied(),
    }
}

/// For the services' `GetProcAddress`: the export `symbol` (a name, or `#n`) of the title's
/// image at `base`, one of its libraries or its executable. Windows' own does not know images
/// it did not load.
pub fn export_at(base: usize, symbol: &str) -> Option<usize> {
    let library = LIBRARIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .values()
        .find(|l| l.base == base)?
        .clone();
    lookup(&library, symbol)
}

/// Tells the look-ups the title's executable's exports (by name), as mapped at `base`.
pub fn add_executable(file: &str, base: usize, exports: HashMap<String, usize>) {
    let name = file.to_ascii_lowercase();
    let executable = Arc::new(Library {
        name: name.clone(),
        base,
        exports,
        ordinals: HashMap::new(),
        entry: None,
        tls_callbacks: Vec::new(),
    });
    LIBRARIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(name, executable);
}

/// Maps the title's library `file` if it is one and not mapped yet: `Ok(None)` if there is no
/// such file in the title's folder.
pub fn load(file: &str) -> Result<Option<Arc<Library>>, String> {
    /// Names found not to be libraries of the title's, so that the folder is looked in once.
    static NOT: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let name = file.to_ascii_lowercase();
    if let Some(l) = known(&name) {
        return Ok(Some(l));
    }
    let Some(folder) = FOLDER.get() else {
        return Ok(None);
    };
    if NOT.lock().unwrap_or_else(|e| e.into_inner()).contains(&name) {
        return Ok(None);
    }
    let path = folder.join(file);
    if !path.is_file() {
        NOT.lock().unwrap_or_else(|e| e.into_inner()).push(name);
        return Ok(None);
    }
    let bytes: &'static [u8] = Box::leak(
        std::fs::read(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            .into_boxed_slice(),
    );
    let image = Image::parse(bytes).map_err(|e| format!("{file}: {e}"))?;
    let mapped = map::map(&image).map_err(|e| format!("{file}: {e}"))?;
    // Its thread-local storage: a slot of its own, in its `_tls_index`, before any of its code
    // runs (its C++ runtime's thread-safe statics count on it).
    let tls_callbacks = match TLS_DIR.get() {
        Some(dir) => crate::tls::prepare_library(&image, &mapped, dir)
            .map_err(|e| format!("{file}: {e}"))?
            .map_or_else(Vec::new, |t| {
                crate::live::line(&format!(
                    "title library {file}: TLS index {}, {} bytes",
                    t.index, t.size
                ));
                t.callbacks
            }),
        None => Vec::new(),
    };
    let mut exports = HashMap::new();
    let mut ordinals = HashMap::new();
    if let Some(table) = image.exports().map_err(|e| format!("{file}: {e}"))? {
        for entry in &table.entries {
            if let Some(forward) = &entry.forward {
                tracing::warn!(file, forward, "a library export forwards elsewhere: not bound");
                continue;
            }
            if entry.rva == 0 {
                continue;
            }
            let at = mapped.at(entry.rva);
            ordinals.insert(entry.ordinal, at);
            if let Some(n) = &entry.name {
                exports.insert(n.clone(), at);
            }
        }
    }
    let library = Arc::new(Library {
        name: name.clone(),
        base: mapped.base(),
        exports,
        ordinals,
        entry: (image.header.entry_rva != 0).then(|| mapped.at(image.header.entry_rva)),
        tls_callbacks,
    });
    LIBRARIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(name.clone(), library.clone());
    crate::run::add_title_image(mapped.base(), mapped.size());
    arclab_services::runtime::set_image_path(mapped.base(), &path);
    let summary = bind::bind(&image, &mapped).map_err(|e| format!("{file}: {e}"))?;
    mapped.protect(&image).map_err(|e| format!("{file}: {e}"))?;
    mapped
        .register_unwind(&image)
        .map_err(|e| format!("{file}: {e}"))?;
    crate::live::line(&format!(
        "title library {file} mapped at {:#x} ({} exports; imports: {} direct, {} forwarded, {} provided, {} emulated, {} missing)",
        mapped.base(),
        library.exports.len(),
        summary.direct,
        summary.forwarded,
        summary.provided,
        summary.emulated,
        summary.missing
    ));
    READY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .push(library.clone());
    Ok(Some(library))
}

/// Runs the entry point (`DLL_PROCESS_ATTACH`) of every library bound since the last call, in
/// the order they were bound. One at a time, as under the Windows loader lock.
pub fn attach_all() {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let next = {
            let mut ready = READY.lock().unwrap_or_else(|e| e.into_inner());
            let (list, done) = &mut *ready;
            let next = list.get(*done).cloned();
            if next.is_some() {
                *done += 1;
            }
            next
        };
        let Some(library) = next else { return };
        // Its TLS callbacks first, as Windows runs them before the entry point.
        for &callback in &library.tls_callbacks {
            // SAFETY: the library's own callback, with the process-attach reason.
            unsafe {
                let f: unsafe extern "system" fn(usize, u32, usize) = std::mem::transmute(callback);
                f(library.base, 1, 0);
            }
        }
        let Some(entry) = library.entry else { continue };
        // SAFETY: the library's entry point, as Windows would call it on loading it.
        let ok = unsafe {
            let main: unsafe extern "system" fn(usize, u32, usize) -> i32 = std::mem::transmute(entry);
            main(library.base, 1, 0)
        };
        crate::live::line(&format!(
            "title library {} attached: {}",
            library.name,
            if ok != 0 { "ok" } else { "its entry point failed" }
        ));
    }
}

/// For the services' `LoadLibrary`: the base of the title's library `file`, mapped and
/// attached; `Ok(None)` if it is not one.
pub fn load_attached(file: &str) -> Result<Option<usize>, String> {
    let library = load(file)?;
    if library.is_some() {
        attach_all();
    }
    Ok(library.map(|l| l.base))
}
