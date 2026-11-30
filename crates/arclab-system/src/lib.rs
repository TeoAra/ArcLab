//! The console's system services, served on Windows.
//!
//! The title imports 181 functions that Windows does not have: the console's graphics
//! (`d3d12_xs`), memory (`xmem`), audio, input, storage and media modules. This crate
//! serves them one at a time, in the order the title needs them (`docs/m2-start.md`).
//! [`provided`] tells the loader which ones it serves; each module notes what the title
//! asked of it ([`notes`]) for the run's report.
//!
//! Every function here is called by title code with the Windows x64 calling convention,
//! and must never unwind: they return failure codes instead of panicking.

use std::sync::Mutex;

pub mod d3d12x;
pub mod xmem;

/// The address of ArcLab's function for `function` of `module` (lower case, with `.dll`),
/// if it serves it.
pub fn provided(module: &str, function: &str) -> Option<usize> {
    let f: usize = match (module, function) {
        ("d3d12_xs.dll", "D3D12ConfigureVirtualMemoryX") => {
            d3d12x::configure_virtual_memory as *const () as usize
        }
        ("xmem.dll", "XMemVirtualAlloc") => xmem::virtual_alloc as *const () as usize,
        ("xmem.dll", "XMemAllocatePhysicalPages") => xmem::allocate_physical_pages as *const () as usize,
        ("xmem.dll", "XMemFreePhysicalPages") => xmem::free_physical_pages as *const () as usize,
        ("xmem.dll", "XMemMapPhysicalPages") => xmem::map_physical_pages as *const () as usize,
        ("xmem.dll", "XMemMapPhysicalPagesScatter") => xmem::map_physical_pages_scatter as *const () as usize,
        ("xmem.dll", "XMemAlloc") => xmem::alloc as *const () as usize,
        ("xmem.dll", "XMemFree") => xmem::free as *const () as usize,
        ("xmem.dll", "XMemAllocDefault") => xmem::alloc_default as *const () as usize,
        ("xmem.dll", "XMemFreeDefault") => xmem::free_default as *const () as usize,
        ("xmem.dll", "XMemIsToolsMemAvailable") => xmem::is_tools_mem_available as *const () as usize,
        ("xmem.dll", "XMemGetWorkingSetStatistics") => xmem::working_set_statistics as *const () as usize,
        // VirtualFree inside ArcLab's placeholder reservations must unmap what is there.
        ("api-ms-win-core-memory-l1-1-0.dll", "VirtualFree") => xmem::virtual_free as *const () as usize,
        _ => return None,
    };
    Some(f)
}

static NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());
const MOST_NOTES: usize = 500;

/// Writes down something the title asked for (at most 500 notes).
pub(crate) fn note(text: String) {
    if let Some(live) = LIVE.get() {
        live(&text);
    }
    if let Ok(mut notes) = NOTES.try_lock()
        && notes.len() < MOST_NOTES
    {
        notes.push(text);
    }
}

/// Where notes also go as they are made (the loader's live trace, which survives a
/// process that dies at once, such as on heap corruption).
static LIVE: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Sends every note to `sink` as well, as it is made (once).
pub fn set_live_sink(sink: fn(&str)) {
    let _ = LIVE.set(sink);
}

/// What the title asked of ArcLab's services so far, in order.
pub fn notes() -> Vec<String> {
    NOTES.try_lock().map(|n| n.clone()).unwrap_or_default()
}

/// `HRESULT` values.
pub mod hresult {
    pub const S_OK: i32 = 0;
    pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
    pub const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
    pub const E_OUTOFMEMORY: i32 = 0x8007_000e_u32 as i32;
}
