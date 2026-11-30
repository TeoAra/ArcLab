//! ArcLab's console memory (`arclab-system`'s `xmem`), under the names the services ported
//! from the VIctory projects call it by: DirectStorage writes a request's destination
//! straight into physical pages, and its tests make pages with the console's functions.

#![allow(non_snake_case)]

#[cfg(test)]
use std::ffi::c_void;

pub(crate) use arclab_system::xmem::{
    map_costs, page_window, pages_known, pages_shown, pages_written, stream_notice, write_physical,
};

/// `XMemAllocatePhysicalPages`, as VIctory's tests call it.
#[cfg(test)]
pub(crate) fn XMemAllocatePhysicalPages(flags: u64, count: *mut usize, pages: *mut usize) -> i32 {
    // SAFETY: as the console's function, with the caller's pointers.
    unsafe { arclab_system::xmem::allocate_physical_pages(flags, count, pages) }
}

/// `XMemFreePhysicalPages`.
#[cfg(test)]
pub(crate) fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> i32 {
    // SAFETY: as above.
    unsafe { arclab_system::xmem::free_physical_pages(n, pages) }
}

/// `XMemVirtualAlloc`.
#[cfg(test)]
pub(crate) fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    // SAFETY: as above.
    unsafe { arclab_system::xmem::virtual_alloc(base as usize, size, kind, flags, protect) as *mut c_void }
}

/// `XMemMapPhysicalPages`.
#[cfg(test)]
pub(crate) fn XMemMapPhysicalPages(address: *mut c_void, n: usize, pages: *const usize) -> *mut c_void {
    // SAFETY: as above.
    unsafe { arclab_system::xmem::map_physical_pages(address as usize, n, pages) as *mut c_void }
}
