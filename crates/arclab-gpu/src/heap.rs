//! The console's memory as the title asks about it: one pool that the processor and the
//! graphics card share.
//!
//! The console has unified memory. Its `GetCustomHeapProperties` answers that every heap type
//! lives in that one pool (L0), with processor pages that are not mapped for the default heap
//! and written back (cached) for the upload and readback heaps (the VIctory projects' notes).
//! The title builds its own heaps from these answers, so ArcLab gives the console's answers
//! and decides where each heap goes on the B580 when the title creates it.

use crate::object::This;

/// `D3D12_HEAP_PROPERTIES`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapProperties {
    pub kind: u32,
    pub cpu_pages: u32,
    pub pool: u32,
    pub creation_nodes: u32,
    pub visible_nodes: u32,
}
const _: () = assert!(size_of::<HeapProperties>() == 20);

/// `D3D12_HEAP_TYPE`s.
pub const DEFAULT: u32 = 1;
pub const UPLOAD: u32 = 2;
pub const READBACK: u32 = 3;
pub const CUSTOM: u32 = 4;
/// `D3D12_CPU_PAGE_PROPERTY`s.
pub const NOT_AVAILABLE: u32 = 1;
pub const WRITE_BACK: u32 = 3;
/// `D3D12_MEMORY_POOL_L0`: on the console, its one pool of unified memory.
pub const L0: u32 = 1;

/// What the console answers for heaps of type `kind` on the nodes `nodes`.
pub fn console_properties(nodes: u32, kind: u32) -> HeapProperties {
    let nodes = nodes.max(1);
    let (cpu_pages, pool) = match kind {
        DEFAULT => (NOT_AVAILABLE, L0),
        UPLOAD | READBACK => (WRITE_BACK, L0),
        _ => (0, 0),
    };
    HeapProperties {
        kind: CUSTOM,
        cpu_pages,
        pool,
        creation_nodes: nodes,
        visible_nodes: nodes,
    }
}

/// Device method `GetCustomHeapProperties(nodes, kind)`. The title passes the pointer for the
/// result first, before the device, and gets it back (as its calls show).
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn custom_properties(
    out: *mut HeapProperties,
    _device: This,
    nodes: u32,
    kind: u32,
) -> *mut HeapProperties {
    if !matches!(kind, DEFAULT | UPLOAD | READBACK) {
        tracing::warn!(
            kind,
            "custom heap properties asked for a heap type with no console answer"
        );
    }
    // SAFETY: the title passes room for the result (null is tolerated).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = console_properties(nodes, kind);
    }
    out
}

/// Page pools: runs of 64 KiB pages in console memory that the title maps into its tiled
/// resources by page index (its streaming pool among them). Each is its first address and
/// page count; a handle is an index plus one, and a pool taken back leaves `None`.
static PAGE_POOLS: std::sync::Mutex<Vec<Option<(u64, u32)>>> = std::sync::Mutex::new(Vec::new());

fn page_pools() -> std::sync::MutexGuard<'static, Vec<Option<(u64, u32)>>> {
    PAGE_POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The page pool with handle `handle`: first address and page count.
pub fn page_pool(handle: usize) -> Option<(u64, u32)> {
    page_pools().get(handle.checked_sub(1)?).copied().flatten()
}

/// The console's device method 0x250, `RegisterPagePoolX(address, pages, handle out)` (the
/// VIctory projects' notes give its arguments).
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn register_page_pool(
    _device: This,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> crate::object::HRESULT {
    if out.is_null() || pages == 0 || !address.is_multiple_of(64 << 10) {
        return crate::object::E_INVALIDARG;
    }
    let mut pools = page_pools();
    pools.push(Some((address, pages)));
    let handle = pools.len();
    tracing::info!(
        handle,
        address = format_args!("{address:#x}"),
        pages,
        mib = (u64::from(pages) * 64) >> 10,
        "page pool"
    );
    // SAFETY: checked non-null; the title's room for a handle.
    unsafe { out.write(handle) };
    crate::object::S_OK
}

/// The console's device method 0x258, `UnregisterPagePoolX(handle)`.
pub extern "system" fn unregister_page_pool(_device: This, handle: usize) -> crate::object::HRESULT {
    match page_pools().get_mut(handle.wrapping_sub(1)) {
        Some(pool @ Some(_)) => {
            *pool = None;
            crate::object::S_OK
        }
        _ => crate::object::E_INVALIDARG,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_heap_type_is_in_the_one_pool() {
        for kind in [DEFAULT, UPLOAD, READBACK] {
            let p = console_properties(0, kind);
            assert_eq!(
                (p.kind, p.pool, p.creation_nodes, p.visible_nodes),
                (CUSTOM, L0, 1, 1)
            );
        }
        assert_eq!(console_properties(1, DEFAULT).cpu_pages, NOT_AVAILABLE);
        assert_eq!(console_properties(1, UPLOAD).cpu_pages, WRITE_BACK);
        assert_eq!(console_properties(1, READBACK).cpu_pages, WRITE_BACK);
    }

    #[test]
    fn the_result_comes_back_through_the_first_pointer() {
        let mut out = HeapProperties {
            kind: 0,
            cpu_pages: 0,
            pool: 0,
            creation_nodes: 0,
            visible_nodes: 0,
        };
        // SAFETY: a valid out pointer; the device is not read.
        let back = unsafe { custom_properties(&raw mut out, std::ptr::null(), 1, UPLOAD) };
        assert_eq!(back, &raw mut out);
        assert_eq!(out, console_properties(1, UPLOAD));
    }
}
