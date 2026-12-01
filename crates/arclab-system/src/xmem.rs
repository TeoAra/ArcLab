//! `xmem.dll`: the console's memory.
//!
//! The title reserves large address ranges, allocates "physical" pages of 64 KiB and maps
//! them into its reservations, at more than one address if it likes. Here:
//!
//! - a physical allocation is a pagefile-backed section (`SEC_RESERVE`, so only pages that
//!   get mapped are committed), and a page is a 64 KiB slice of it;
//! - a reservation of 64 KiB pages is a Windows placeholder; mapping pages replaces parts of
//!   it with views of the sections, unmapping turns them back into placeholders. ArcLab keeps
//!   its own model of each reservation's segments (placeholder, view or private memory) and
//!   splits and coalesces placeholders to match.
//!
//! Page numbers count 4 KiB frames, as the console's do: a 64 KiB page's number is a
//! multiple of 16, and the title keeps them as 21-bit `number >> 4` (VIctory's notes).
//! Number 0 means "no page" in the scatter call, so numbering starts at 16.
//!
//! What the console adds to Windows' flags (from the VIctory projects' notes): in the
//! allocation type, `0x2000_0000` asks for 2 MiB pages and, with `0x40_0000`, 64 KiB pages;
//! in the protection, bits above `0x1ff` say how the GPU reaches the memory; the XMem flags
//! choose the address range (32-bit memory in the low 4 GiB, else from 4 GiB to 2^40 or to
//! the limit in bits 12-14).

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_RELEASE,
    MEM_RESERVE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3, MemExtendedParameterAddressRequirements,
    PAGE_NOACCESS, PAGE_READWRITE, SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::note;

/// A console physical page.
pub const PAGE: usize = 64 << 10;
/// 4 KiB frames in a page: the step between page numbers.
const FRAMES: usize = PAGE >> 12;

/// Allocation-type bits the console adds.
const PAGES_2M: u32 = 0x2000_0000;
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// Windows' protection constants and `PAGE_GUARD`; the console's GPU bits lie above.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags: memory both processors reach, and 32-bit memory.
const GRAPHICS: u64 = 3;
const ADDRESS_32BIT: u64 = 4;
/// `MEM_REPLACE_PLACEHOLDER`, `MEM_RESERVE_PLACEHOLDER`, and `VirtualFree`'s placeholder
/// flags (`MEM_COALESCE_PLACEHOLDERS`, `MEM_PRESERVE_PLACEHOLDER`).
const REPLACE_PLACEHOLDER: u32 = 0x4000;
const RESERVE_PLACEHOLDER: u32 = 0x4_0000;
const COALESCE: u32 = 0x1;
const PRESERVE: u32 = 0x2;

/// A physical allocation: a section of the pages asked for in one call. Closed when its last page is freed
/// and its last view unmapped.
#[derive(Debug)]
struct Section {
    handle: usize,
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: a section handle this module created.
        unsafe { CloseHandle(self.handle as HANDLE) };
    }
}

/// What occupies a part of a reservation.
#[derive(Debug, Clone)]
enum Segment {
    Placeholder,
    /// A view of `section`'s pages from `first` on.
    View {
        section: Arc<Section>,
        first: usize,
    },
    /// Private memory committed into the reservation.
    Private,
}

/// A placeholder reservation and its segments: start address to (length, segment).
#[derive(Debug)]
struct Reservation {
    size: usize,
    segments: BTreeMap<usize, (usize, Segment)>,
}

#[derive(Default)]
struct Memory {
    /// Page number to (section, index of the page in it).
    pages: HashMap<usize, (Arc<Section>, usize)>,
    next_number: usize,
    /// Reservations by start address.
    reservations: BTreeMap<usize, Reservation>,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

fn with_memory<T>(f: impl FnOnce(&mut Memory) -> T) -> T {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    let memory = guard.get_or_insert_with(|| Memory {
        next_number: FRAMES,
        ..Default::default()
    });
    f(memory)
}

/// Ranges of title memory unmapped (and perhaps mapped again) since the last
/// [`take_changed`], and whether there were more than it keeps.
static CHANGED: Mutex<(Vec<(usize, usize)>, bool)> = Mutex::new((Vec::new(), false));

fn note_changed(a: usize, b: usize) {
    let mut changed = CHANGED.lock().unwrap_or_else(|e| e.into_inner());
    if changed.0.len() < 4096 {
        changed.0.push((a, b));
    } else {
        changed.1 = true;
    }
}

/// The ranges of title memory unmapped or remapped since the last call (one reader: the
/// graphics side, which keeps what it knows of title memory up to date with them), and whether
/// there were more than were kept (then anything may have changed).
pub fn take_changed() -> (Vec<(usize, usize)>, bool) {
    std::mem::take(&mut *CHANGED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Runs `f` while no title memory is unmapped or remapped: for reading title memory the title
/// may unmap from another thread meanwhile (its page mapping copies). Measured: a texture
/// unmapped while the graphics side read it for changes, and ArcLab faulted on the read.
pub fn unchanging<T>(f: impl FnOnce() -> T) -> T {
    let _held = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

fn process() -> HANDLE {
    // SAFETY: no preconditions.
    unsafe { GetCurrentProcess() }
}

/// The address range XMem flags allow: first and last address.
fn address_range(flags: u64) -> (usize, usize) {
    if flags & ADDRESS_32BIT != 0 {
        return (0x1_0000, u32::MAX as usize);
    }
    let bits = match flags >> 12 & 7 {
        0 => 40,
        field => 47 - field as u32,
    };
    (1 << 32, (1usize << bits) - 1)
}

/// `VirtualAlloc2` at an address of Windows' choice within `[lowest, highest]`.
fn alloc_in_range(
    size: usize,
    kind: u32,
    protect: u32,
    lowest: usize,
    highest: usize,
    align: usize,
) -> usize {
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: align,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // SAFETY: the parameter points at `requirements`, which outlives the call.
    unsafe {
        VirtualAlloc2(
            process(),
            std::ptr::null(),
            size,
            kind,
            protect,
            &mut parameter,
            1,
        ) as usize
    }
}

/// The reservation holding `[address, address + len)`, if one does.
fn reservation_of(memory: &mut Memory, address: usize, len: usize) -> Option<(usize, &mut Reservation)> {
    let (&start, r) = memory.reservations.range_mut(..=address).next_back()?;
    (address + len <= start + r.size).then_some((start, r))
}

impl Reservation {
    /// Ensures a segment boundary at `at`. A view cut in two is unmapped and mapped again
    /// as two views.
    fn split_at(&mut self, at: usize) -> bool {
        let Some((&start, &(len, ref segment))) = self.segments.range(..at).next_back() else {
            return true;
        };
        if at >= start + len {
            return true;
        }
        let segment = segment.clone();
        let head = at - start;
        // SAFETY (all calls below): ranges this module reserved and tracks.
        match segment {
            Segment::Placeholder => {
                if unsafe { VirtualFree(start as *mut c_void, head, MEM_RELEASE | PRESERVE) } == 0 {
                    return false;
                }
            }
            Segment::Private => {
                // Back to a placeholder, split, and committed again on both sides.
                if unsafe { VirtualFree(start as *mut c_void, len, MEM_RELEASE | PRESERVE) } == 0
                    || unsafe { VirtualFree(start as *mut c_void, head, MEM_RELEASE | PRESERVE) } == 0
                    || !commit_private(start, head, PAGE_READWRITE)
                    || !commit_private(at, len - head, PAGE_READWRITE)
                {
                    return false;
                }
            }
            Segment::View { ref section, first } => {
                let view = MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: start as *mut c_void,
                };
                if unsafe { UnmapViewOfFile2(process(), view, PRESERVE) } == 0
                    || unsafe { VirtualFree(start as *mut c_void, head, MEM_RELEASE | PRESERVE) } == 0
                    || !map_view(start, head, section, first)
                    || !map_view(at, len - head, section, first + head / PAGE)
                {
                    return false;
                }
            }
        }
        let tail = match segment {
            Segment::View { section, first } => Segment::View {
                section,
                first: first + head / PAGE,
            },
            other => other,
        };
        if let Some(entry) = self.segments.get_mut(&start) {
            entry.0 = head;
        }
        self.segments.insert(at, (len - head, tail));
        true
    }

    /// Makes `[a, b)` one placeholder: boundaries at both ends, views unmapped and private
    /// memory released (to placeholders), and the pieces coalesced.
    fn make_placeholder(&mut self, a: usize, b: usize) -> bool {
        note_changed(a, b);
        if !self.split_at(a) || !self.split_at(b) {
            return false;
        }
        let inside: Vec<(usize, usize, Segment)> = self
            .segments
            .range(a..b)
            .map(|(&s, (l, seg))| (s, *l, seg.clone()))
            .collect();
        for (start, len, segment) in &inside {
            // SAFETY: ranges this module tracks.
            let ok = match segment {
                Segment::Placeholder => true,
                Segment::View { .. } => {
                    let view = MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: *start as *mut c_void,
                    };
                    unsafe { UnmapViewOfFile2(process(), view, PRESERVE) != 0 }
                }
                Segment::Private => unsafe {
                    VirtualFree(*start as *mut c_void, *len, MEM_RELEASE | PRESERVE) != 0
                },
            };
            if !ok {
                return false;
            }
        }
        if inside.len() > 1 {
            // SAFETY: `[a, b)` is exactly the adjacent placeholders just made.
            if unsafe { VirtualFree(a as *mut c_void, b - a, MEM_RELEASE | COALESCE) } == 0 {
                return false;
            }
        }
        for (start, _, _) in &inside {
            self.segments.remove(start);
        }
        self.segments.insert(a, (b - a, Segment::Placeholder));
        true
    }

    /// Maps `pages` (section and index each) at `a`, which [`Self::make_placeholder`] made
    /// one placeholder of: one view per run of consecutive pages of one section.
    fn map_pages(&mut self, a: usize, pages: &[(Arc<Section>, usize)]) -> bool {
        let end = a + pages.len() * PAGE;
        let mut i = 0;
        while i < pages.len() {
            let (section, first) = &pages[i];
            let run = 1 + pages[i + 1..]
                .iter()
                .zip(1..)
                .take_while(|((s, index), k)| Arc::ptr_eq(s, section) && *index == first + k)
                .count();
            let at = a + i * PAGE;
            let len = run * PAGE;
            // Split this run off the front of the placeholder, unless it is all that is left.
            if at + len < end {
                // SAFETY: the front of the placeholder `[at, end)`.
                if unsafe { VirtualFree(at as *mut c_void, len, MEM_RELEASE | PRESERVE) } == 0 {
                    return false;
                }
            }
            if !map_view(at, len, section, *first) {
                return false;
            }
            self.segments.remove(&at);
            self.segments.insert(
                at,
                (
                    len,
                    Segment::View {
                        section: section.clone(),
                        first: *first,
                    },
                ),
            );
            if at + len < end {
                self.segments
                    .insert(at + len, (end - at - len, Segment::Placeholder));
            }
            i += run;
        }
        true
    }
}

/// Maps `len` bytes of `section` from page `first` in place of the placeholder at `at`, and
/// commits them (a `SEC_RESERVE` section's pages are committed through a view).
fn map_view(at: usize, len: usize, section: &Section, first: usize) -> bool {
    // SAFETY: a section this module created, in place of a placeholder it tracks.
    let view = unsafe {
        MapViewOfFile3(
            section.handle as HANDLE,
            process(),
            at as *const c_void,
            (first * PAGE) as u64,
            len,
            REPLACE_PLACEHOLDER,
            PAGE_READWRITE,
            std::ptr::null_mut(),
            0,
        )
    };
    if view.Value as usize != at {
        return false;
    }
    // SAFETY: the view just mapped.
    !unsafe { VirtualAlloc(at as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null()
}

/// Commits private memory in place of the placeholder at `at`.
fn commit_private(at: usize, len: usize, protect: u32) -> bool {
    // SAFETY: in place of a placeholder this module tracks.
    let got = unsafe {
        VirtualAlloc2(
            process(),
            at as *const c_void,
            len,
            MEM_RESERVE | MEM_COMMIT | REPLACE_PLACEHOLDER,
            protect,
            std::ptr::null_mut(),
            0,
        )
    };
    got as usize == at
}

fn host_protection(protect: u32) -> u32 {
    match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    }
}

/// `XMemVirtualAlloc(address, size, allocation type, XMem flags, protection)`.
///
/// # Safety
/// Called by title code; changes the process's address space as asked.
pub unsafe extern "system" fn virtual_alloc(
    base: usize,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> usize {
    let host_kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    let protection = host_protection(protect);
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    // A placeholder the title reserves itself (`MEM_RESERVE_PLACEHOLDER`): it splits it with
    // `VirtualFree` and fills the pieces with placeholders for physical pages, which it then
    // maps. ArcLab tracks it like its own, so that the splits, the pieces and the mappings all
    // happen in its model of the reservation.
    let title_placeholder = kind & RESERVE_PLACEHOLDER != 0 && kind & MEM_COMMIT == 0;
    let at = if base == 0 {
        let (lowest, highest) = address_range(flags);
        if placeholder || title_placeholder {
            let at = alloc_in_range(
                size,
                MEM_RESERVE | RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                lowest,
                highest,
                0,
            );
            if at != 0 {
                with_memory(|m| {
                    let mut segments = BTreeMap::new();
                    segments.insert(at, (size, Segment::Placeholder));
                    m.reservations.insert(at, Reservation { size, segments });
                });
            }
            at
        } else {
            let align = if kind & PAGES_64K == PAGES_2M { 2 << 20 } else { 0 };
            alloc_in_range(size, host_kind | MEM_RESERVE, protection, lowest, highest, align)
        }
    } else {
        let inside = with_memory(|m| {
            let (_, r) = reservation_of(m, base, size)?;
            if kind & MEM_COMMIT == 0 {
                // A reservation inside one of ours: it already is.
                return Some(base);
            }
            let ok = r.make_placeholder(base, base + size) && {
                let committed = commit_private(base, size, protection);
                if committed && let Some(entry) = r.segments.get_mut(&base) {
                    entry.1 = Segment::Private;
                }
                committed
            };
            Some(if ok { base } else { 0 })
        });
        match inside {
            Some(at) => at,
            // SAFETY: the title's own request, cleaned of console bits.
            None => unsafe {
                VirtualAlloc2(
                    process(),
                    base as *const c_void,
                    size,
                    host_kind,
                    protection,
                    std::ptr::null_mut(),
                    0,
                ) as usize
            },
        }
    };
    note(format!(
        "xmem XMemVirtualAlloc({base:#x}, {size:#x}, type {kind:#x}, flags {flags:#x}, protect {protect:#x}) = {at:#x}{}",
        if placeholder {
            " (placeholder for physical pages)"
        } else if title_placeholder {
            " (the title's placeholder)"
        } else {
            ""
        }
    ));
    at
}

/// `XMemAllocatePhysicalPages(flags, count in/out, page numbers out)`: all or nothing.
///
/// # Safety
/// `count` and `pages` are the title's: room for `*count` page numbers.
pub unsafe extern "system" fn allocate_physical_pages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> i32 {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    // SAFETY: a pagefile-backed section, reserved (pages committed when mapped).
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE | SEC_RESERVE,
            (size as u64 >> 32) as u32,
            size as u32,
            std::ptr::null(),
        )
    };
    if handle.is_null() {
        note(format!(
            "xmem XMemAllocatePhysicalPages({n} pages, flags {flags:#x}): refused by Windows"
        ));
        // SAFETY: checked non-null.
        unsafe { *count = 0 };
        return 0;
    }
    let section = Arc::new(Section {
        handle: handle as usize,
    });
    let first = with_memory(|m| {
        let first = m.next_number;
        m.next_number += n * FRAMES;
        for index in 0..n {
            m.pages.insert(first + index * FRAMES, (section.clone(), index));
        }
        first
    });
    for index in 0..n {
        // SAFETY: the title's array holds `n` page numbers.
        unsafe { *pages.add(index) = first + index * FRAMES };
    }
    note(format!(
        "xmem XMemAllocatePhysicalPages({n} pages = {:.1} MiB, flags {flags:#x}): numbers {first:#x}..",
        size as f64 / (1 << 20) as f64
    ));
    1
}

/// Makes `[start, start + len)` one view of one section, holding the bytes it held: for memory
/// the graphics card must reach as one allocation (Direct3D 12 opens a heap on memory inside
/// one allocation only, and the title places its 38 MiB descriptor heap over three physical
/// allocations of its own, three views side by side). The pages are copied into a new
/// section, mapped there in their place, and the title's page numbers for them name the new
/// pages from then on, so its own later maps and unmaps of them stay right.
///
/// Refused (false, nothing changed) unless the range is views only, inside one reservation,
/// with none of its pages mapped anywhere else (an alias would no longer see the same bytes).
///
/// # Safety
/// No thread uses `[start, start + len)` meanwhile.
pub unsafe fn make_one_view(start: usize, len: usize) -> bool {
    if len == 0 || !start.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
        return false;
    }
    with_memory(|m| {
        // What is mapped there now, page by page: (section, index).
        let mut old: Vec<(Arc<Section>, usize)> = Vec::with_capacity(len / PAGE);
        {
            let Some((_, r)) = reservation_of(m, start, len) else {
                return false;
            };
            let mut at = start;
            while at < start + len {
                let Some((&s, (l, seg))) = r.segments.range(..=at).next_back() else {
                    return false;
                };
                let Segment::View { section, first } = seg else {
                    return false;
                };
                if at >= s + l {
                    return false;
                }
                let end = (s + l).min(start + len);
                for page in (at - s) / PAGE..(end - s) / PAGE {
                    old.push((section.clone(), first + page));
                }
                at = end;
            }
        }
        if old.len() != len / PAGE {
            return false;
        }
        // No page of the range mapped elsewhere.
        let here: std::collections::HashSet<(usize, usize)> =
            old.iter().map(|(s, i)| (Arc::as_ptr(s) as usize, *i)).collect();
        for (&rs, r) in &m.reservations {
            for (&s, (l, seg)) in &r.segments {
                if let Segment::View { section, first } = seg
                    && !(s >= start && s + l <= start + len)
                {
                    let key = Arc::as_ptr(section) as usize;
                    if (0..l / PAGE).any(|p| here.contains(&(key, first + p))) {
                        let _ = rs;
                        return false;
                    }
                }
            }
        }
        // The new section, its bytes copied through a view of its own.
        // SAFETY: a pagefile-backed section of ours.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                (len as u64 >> 32) as u32,
                len as u32,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            return false;
        }
        let section = Arc::new(Section {
            handle: handle as usize,
        });
        // SAFETY: a view of the new section where Windows likes, committed, filled with the
        // range's bytes, and unmapped.
        unsafe {
            let copy = MapViewOfFile3(
                handle,
                process(),
                std::ptr::null(),
                0,
                len,
                0,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            if copy.Value.is_null() {
                return false;
            }
            if VirtualAlloc(copy.Value, len, MEM_COMMIT, PAGE_READWRITE).is_null() {
                UnmapViewOfFile2(process(), copy, 0);
                return false;
            }
            std::ptr::copy_nonoverlapping(start as *const u8, copy.Value.cast::<u8>(), len);
            UnmapViewOfFile2(process(), copy, 0);
        }
        let Some((_, r)) = reservation_of(m, start, len) else {
            return false;
        };
        if !r.make_placeholder(start, start + len) || !map_view(start, len, &section, 0) {
            return false;
        }
        r.segments.insert(
            start,
            (
                len,
                Segment::View {
                    section: section.clone(),
                    first: 0,
                },
            ),
        );
        // The title's numbers for the old pages now name the new ones.
        let index_of: std::collections::HashMap<(usize, usize), usize> = old
            .iter()
            .enumerate()
            .map(|(k, (s, i))| ((Arc::as_ptr(s) as usize, *i), k))
            .collect();
        for entry in m.pages.values_mut() {
            if let Some(&k) = index_of.get(&(Arc::as_ptr(&entry.0) as usize, entry.1)) {
                *entry = (section.clone(), k);
            }
        }
        true
    })
}

/// `XMemFreePhysicalPages(count, page numbers)`. Pages still mapped stay readable through
/// their views until unmapped.
///
/// # Safety
/// `pages` holds `n` page numbers.
pub unsafe extern "system" fn free_physical_pages(n: usize, pages: *const usize) -> i32 {
    if pages.is_null() {
        return 0;
    }
    // SAFETY: as the title passes them.
    let numbers = unsafe { std::slice::from_raw_parts(pages, n) };
    // Dropped after the lock: the last page of a section closes it.
    let freed: Vec<_> = with_memory(|m| {
        numbers
            .iter()
            .filter_map(|number| m.pages.remove(number))
            .collect()
    });
    note(format!(
        "xmem XMemFreePhysicalPages({n} pages): {} known",
        freed.len()
    ));
    drop(freed);
    1
}

/// Looks up page numbers; `None` if one is unknown.
fn lookup(memory: &Memory, numbers: &[usize]) -> Option<Vec<(Arc<Section>, usize)>> {
    numbers.iter().map(|n| memory.pages.get(n).cloned()).collect()
}

/// `XMemMapPhysicalPages(address, count, page numbers)`: maps the pages at `address`, or
/// unmaps the range if `pages` is null. Returns `address`, or null on failure.
///
/// # Safety
/// `pages` is null or holds `n` page numbers.
pub unsafe extern "system" fn map_physical_pages(address: usize, n: usize, pages: *const usize) -> usize {
    let numbers = if pages.is_null() {
        None
    } else {
        // SAFETY: as the title passes them.
        Some(unsafe { std::slice::from_raw_parts(pages, n) }.to_vec())
    };
    let len = n * PAGE;
    let ok = address.is_multiple_of(PAGE)
        && with_memory(|m| {
            let found = match &numbers {
                Some(numbers) => match lookup(m, numbers) {
                    Some(found) => Some(found),
                    None => return false,
                },
                None => None,
            };
            let Some((_, r)) = reservation_of(m, address, len) else {
                return false;
            };
            r.make_placeholder(address, address + len)
                && found.is_none_or(|found| r.map_pages(address, &found))
        });
    if !ok {
        note(format!(
            "xmem XMemMapPhysicalPages({address:#x}, {n} pages{}) failed",
            if numbers.is_none() { ", unmap" } else { "" }
        ));
    }
    if ok { address } else { 0 }
}

/// The physical page mapped at `address` (inside a view of one of ArcLab's sections), if any.
fn page_at(memory: &Memory, address: usize) -> Option<(Arc<Section>, usize)> {
    let (&start, r) = memory.reservations.range(..=address).next_back()?;
    if address >= start + r.size {
        return None;
    }
    let (&from, (len, segment)) = r.segments.range(..=address).next_back()?;
    match segment {
        Segment::View { section, first } if address < from + len => {
            Some((section.clone(), first + (address - from) / PAGE))
        }
        _ => None,
    }
}

/// Maps at `[to, to + sources.len() * PAGE)` the physical pages mapped at each of `sources`
/// (one page each): the same pages seen at two addresses, as the console's page mapping copies
/// make them (`CopyPageMappingsBatchX`). False, with nothing changed, if a source has no
/// physical page of ArcLab's or `to` is not in one of its reservations; false as well if
/// Windows refuses to unmap what was at `to` (a heap the graphics card opened over it).
///
/// # Safety
/// No thread uses `[to, to + sources.len() * PAGE)` meanwhile.
pub unsafe fn alias_pages(to: usize, sources: &[usize]) -> bool {
    if !to.is_multiple_of(PAGE) || sources.is_empty() {
        return false;
    }
    let len = sources.len() * PAGE;
    with_memory(|m| {
        let Some(found) = sources.iter().map(|&s| page_at(m, s)).collect::<Option<Vec<_>>>() else {
            return false;
        };
        let Some((_, r)) = reservation_of(m, to, len) else {
            return false;
        };
        r.make_placeholder(to, to + len) && r.map_pages(to, &found)
    })
}

/// Unmaps `[at, at + pages * PAGE)` (placeholders again), as a page mapping copy that maps
/// nothing there does. False as [`alias_pages`].
///
/// # Safety
/// As [`alias_pages`].
pub unsafe fn unmap_pages(at: usize, pages: usize) -> bool {
    if !at.is_multiple_of(PAGE) || pages == 0 {
        return false;
    }
    let len = pages * PAGE;
    with_memory(|m| {
        let Some((_, r)) = reservation_of(m, at, len) else {
            return false;
        };
        r.make_placeholder(at, at + len)
    })
}

/// `XMemMapPhysicalPagesScatter(addresses, count, page numbers)`: page `i` at
/// `addresses[i]`; a null page array or page number 0 unmaps that address.
///
/// # Safety
/// `addresses` holds `n` addresses and `pages`, unless null, `n` page numbers.
pub unsafe extern "system" fn map_physical_pages_scatter(
    addresses: *const usize,
    n: usize,
    pages: *const usize,
) -> i32 {
    if addresses.is_null() {
        return 0;
    }
    for i in 0..n {
        // SAFETY: as the title passes them.
        let (address, number) =
            unsafe { (*addresses.add(i), if pages.is_null() { 0 } else { *pages.add(i) }) };
        let page = [number];
        // SAFETY: one page number, or null to unmap.
        let at = unsafe {
            map_physical_pages(
                address,
                1,
                if number == 0 {
                    std::ptr::null()
                } else {
                    page.as_ptr()
                },
            )
        };
        if at == 0 {
            return 0;
        }
    }
    1
}

/// `VirtualFree` for the title: releasing or decommitting inside one of ArcLab's
/// placeholder reservations unmaps what is there; anything else goes to Windows.
///
/// # Safety
/// Called by title code with `VirtualFree`'s arguments.
pub unsafe extern "system" fn virtual_free(address: usize, size: usize, kind: u32) -> i32 {
    let handled = with_memory(|m| {
        let (start, r) = reservation_of(m, address, size.max(1))?;
        if kind & MEM_RELEASE != 0 && address == start && size == 0 {
            // The whole reservation: back to one placeholder, then released.
            let end = start + r.size;
            let ok = r.make_placeholder(start, end)
                // SAFETY: the reservation's single placeholder.
                && unsafe { VirtualFree(start as *mut c_void, 0, MEM_RELEASE) } != 0;
            if ok {
                m.reservations.remove(&start);
            }
            return Some(ok);
        }
        let end = address + size;
        let a = address & !(PAGE - 1);
        let b = end.next_multiple_of(PAGE);
        Some(r.make_placeholder(a, b))
    });
    match handled {
        Some(ok) => ok.into(),
        // SAFETY: the title's own request, outside ArcLab's reservations.
        None => unsafe { VirtualFree(address as *mut c_void, size, kind) },
    }
}

// The system's own writers into physical pages (DirectStorage, ported from the VIctory
// projects, writes a request's destination straight into the pages its list names). These
// mirror the helpers VIctory's `xmem` offers it, on ArcLab's model of pages and views.

/// The pages under bytes `[offset, offset + len)` of `pages`, as runs of consecutive pages of
/// one section: (section, index of the run's first page in it, pages). `None` if a page is
/// unknown or `pages` ends early.
fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Arc<Section>, usize, usize)>> {
    let end = offset.checked_add(len)?;
    let numbers = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    with_memory(|m| {
        let mut runs: Vec<(Arc<Section>, usize, usize)> = Vec::new();
        for number in numbers {
            let (section, index) = m.pages.get(number)?.clone();
            match runs.last_mut() {
                Some((s, first, n)) if Arc::ptr_eq(s, &section) && *first + *n == index => *n += 1,
                _ => runs.push((section, index, 1)),
            }
        }
        Some(runs)
    })
}

/// Whether every page under bytes `[offset, offset + len)` of `pages` is allocated.
pub fn pages_known(pages: &[usize], offset: usize, len: usize) -> bool {
    runs(pages, offset, len).is_some()
}

/// A view of `n` pages of `section` from page `first`, committed, at an address of
/// Windows' choice; unmapped when dropped.
struct View {
    at: usize,
}

impl View {
    fn map(section: &Section, first: usize, n: usize) -> Option<View> {
        // SAFETY: a section this module created; a view of Windows' choosing.
        let view = unsafe {
            MapViewOfFile3(
                section.handle as HANDLE,
                process(),
                std::ptr::null(),
                (first * PAGE) as u64,
                n * PAGE,
                0,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        let at = view.Value as usize;
        if at == 0 {
            return None;
        }
        let view = View { at };
        // SAFETY: the view just mapped (a `SEC_RESERVE` section's pages commit through it).
        let committed =
            !unsafe { VirtualAlloc(at as *const c_void, n * PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null();
        committed.then_some(view)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: a view this module mapped and nothing else refers to.
        unsafe {
            UnmapViewOfFile2(
                process(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.at as *mut c_void,
                },
                0,
            )
        };
    }
}

/// Bytes of physical pages, writable through a view of their own (see [`page_window`]).
pub struct PageWindow {
    view: View,
    within: usize,
    len: usize,
}

impl PageWindow {
    /// The bytes asked for.
    pub fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view spans the pages under these bytes, and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut((self.view.at + self.within) as *mut u8, self.len) }
    }
}

/// A window onto bytes `[offset, offset + len)` of `pages` when they are consecutive pages
/// of one allocation (one view); `None` otherwise.
pub fn page_window(pages: &[usize], offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(pages, offset, len)?;
    let [(section, first, n)] = runs.as_slice() else {
        return None;
    };
    Some(PageWindow {
        view: View::map(section, *first, *n)?,
        within: offset % PAGE,
        len,
    })
}

/// Writes `data` into `pages` from byte `offset` of the first, run by run through views of
/// their own. False if a page is unknown or a view could not be made.
pub fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let mut done = 0;
    let mut within = offset % PAGE;
    for (section, first, n) in runs {
        let Some(view) = View::map(&section, first, n) else {
            return false;
        };
        let room = (n * PAGE - within).min(data.len() - done);
        // SAFETY: the view spans `n` pages; `within + room` fits in them.
        unsafe { std::ptr::copy_nonoverlapping(data[done..].as_ptr(), (view.at + within) as *mut u8, room) };
        done += room;
        within = 0;
    }
    done == data.len()
}

/// The system wrote bytes `[offset, offset + len)` of `pages`: what the graphics side keeps
/// of them is stale. ArcLab's graphics side comes at milestone 3; nothing to tell yet.
pub fn pages_written(_pages: &[usize], _offset: usize, _len: usize) {}

/// Whether the graphics side is told of system writes before and after (see
/// [`pages_written`]): always, in ArcLab.
pub fn stream_notice() -> bool {
    true
}

/// Where the title sees bytes `[offset, offset + len)` of `pages` now: (address, bytes)
/// runs, in address order, from every view of every reservation that shows them.
pub fn pages_shown(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let mut pieces: Vec<(usize, usize)> = with_memory(|m| {
        let mut pieces = Vec::new();
        for (i, number) in touched.iter().enumerate() {
            let Some((section, index)) = m.pages.get(number) else {
                continue;
            };
            let lo = if i == 0 { offset % PAGE } else { 0 };
            let hi = (end - (first + i) * PAGE).min(PAGE);
            for r in m.reservations.values() {
                for (&start, (seg_len, segment)) in &r.segments {
                    if let Segment::View { section: s, first: f } = segment
                        && Arc::ptr_eq(s, section)
                        && (*f..*f + seg_len / PAGE).contains(index)
                    {
                        pieces.push((start + (index - f) * PAGE + lo, hi - lo));
                    }
                }
            }
        }
        pieces
    });
    pieces.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, bytes) in pieces {
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += bytes,
            _ => runs.push((at, bytes)),
        }
    }
    runs
}

/// What the title's mapping calls cost (a diagnostic of VIctory's): not measured here.
pub fn map_costs() -> Option<String> {
    None
}

/// The title's allocation hooks: the address of its `__XMemAllocationHooks__` export (two
/// routine pointers), or 0.
static HOOKS: OnceLock<usize> = OnceLock::new();

/// Tells `XMemAlloc` and `XMemFree` where the title's allocation hooks are (0: none).
pub fn set_allocation_hooks(address: usize) {
    let _ = HOOKS.set(address);
}

type AllocRoutine = unsafe extern "system" fn(usize, u64) -> usize;
type FreeRoutine = unsafe extern "system" fn(usize, u64);

fn hooks() -> Option<(AllocRoutine, FreeRoutine)> {
    let at = *HOOKS.get()?;
    if at == 0 {
        return None;
    }
    // SAFETY: the export holds two routine pointers of the title.
    let [alloc, free] = unsafe { (at as *const [usize; 2]).read() };
    if alloc == 0 || free == 0 {
        return None;
    }
    // SAFETY: the title's routines of these types.
    unsafe {
        Some((
            std::mem::transmute::<usize, AllocRoutine>(alloc),
            std::mem::transmute::<usize, FreeRoutine>(free),
        ))
    }
}

/// The attribute bit of 32-bit memory, and where the alignment's log2 sits.
const ALLOC_32BIT: u64 = 1 << 33;
const ALIGNMENT_SHIFT: u64 = 24;
/// Our block header: size and alignment of the block, just below the address handed out.
const HEADER: usize = 16;

fn layout(size: usize, attributes: u64) -> Option<std::alloc::Layout> {
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    std::alloc::Layout::from_size_align(size.checked_add(align)?, align).ok()
}

/// `XMemAlloc(size, attributes)`: the title's general allocator, for its middleware too:
/// its own hook if it exports one, else [`alloc_default`].
///
/// # Safety
/// Called by title code.
pub unsafe extern "system" fn alloc(size: usize, attributes: u64) -> usize {
    match hooks() {
        // SAFETY: the title's own routine.
        Some((alloc, _)) => unsafe { alloc(size, attributes) },
        // SAFETY: as above.
        None => unsafe { alloc_default(size, attributes) },
    }
}

/// `XMemFree(address, attributes)`.
///
/// # Safety
/// `address` came from [`alloc`] with these attributes.
pub unsafe extern "system" fn free(address: usize, attributes: u64) {
    match hooks() {
        // SAFETY: the title's own routine.
        Some((_, free)) => unsafe { free(address, attributes) },
        // SAFETY: as above.
        None => unsafe { free_default(address, attributes) },
    }
}

/// `XMemAllocDefault(size, attributes)`: 32-bit memory from a reservation of its own, else
/// a block of the process heap aligned as the attributes ask.
///
/// # Safety
/// Called by title code.
pub unsafe extern "system" fn alloc_default(size: usize, attributes: u64) -> usize {
    if attributes & ALLOC_32BIT != 0 {
        // SAFETY: a new reservation of our choice.
        return unsafe {
            virtual_alloc(
                0,
                size,
                MEM_RESERVE | MEM_COMMIT,
                GRAPHICS | ADDRESS_32BIT,
                PAGE_READWRITE,
            )
        };
    }
    let Some(layout) = layout(size, attributes) else {
        return 0;
    };
    // SAFETY: a layout of non-zero size.
    let block = unsafe { std::alloc::alloc(layout) };
    if block.is_null() {
        return 0;
    }
    // SAFETY: the block holds the alignment (at least the header) and then `size` bytes.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user as usize
    }
}

/// `XMemFreeDefault(address, attributes)`.
///
/// # Safety
/// `address` came from [`alloc_default`] with these attributes.
pub unsafe extern "system" fn free_default(address: usize, attributes: u64) {
    if address == 0 {
        return;
    }
    // SAFETY: a whole reservation or a header-prefixed block, as `alloc_default` made it.
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            VirtualFree(address as *mut c_void, 0, MEM_RELEASE);
            return;
        }
        let user = address as *mut u8;
        let [size, align] = user.sub(HEADER).cast::<[usize; 2]>().read();
        std::alloc::dealloc(
            user.sub(align),
            std::alloc::Layout::from_size_align_unchecked(size, align),
        );
    }
}

/// `XMemIsToolsMemAvailable()`: a retail console has no tools memory.
pub extern "system" fn is_tools_mem_available() -> i32 {
    0
}

/// The title's memory on the console model ArcLab presents, in bytes: (GPU-optimal,
/// standard). Set before the title runs.
static TITLE_LIMIT: (std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize) = (
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
);

/// Tells `XMemGetWorkingSetStatistics` the console model's title memory.
pub fn set_title_limit(gpu_optimal: usize, standard: usize) {
    TITLE_LIMIT
        .0
        .store(gpu_optimal, std::sync::atomic::Ordering::Relaxed);
    TITLE_LIMIT
        .1
        .store(standard, std::sync::atomic::Ordering::Relaxed);
}

/// What `XMemGetWorkingSetStatistics` fills (the layout the VIctory projects' notes give).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// `XMemGetWorkingSetStatistics(which, out)`: the console model's title memory as the limit,
/// and as what is used the title's physical pages. (Not the process's whole commit, as the
/// VIctory projects first answered: that counts the layer's and the driver's memory too, 27 GB
/// against a limit of 13.5 GB in their notes, and a title that budgets its streaming by these
/// figures then believes it is far over.) The title's private memory is not counted yet. No
/// tools memory: a retail console.
///
/// # Safety
/// `out` is null or the title's room for the statistics.
pub unsafe extern "system" fn working_set_statistics(which: u32, out: *mut WorkingSet) -> i32 {
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 0;
    };
    let pages = with_memory(|m| m.pages.len());
    let (gpu_optimal, standard) = (
        TITLE_LIMIT.0.load(std::sync::atomic::Ordering::Relaxed),
        TITLE_LIMIT.1.load(std::sync::atomic::Ordering::Relaxed),
    );
    *out = WorkingSet {
        title_limit: gpu_optimal + standard,
        title_used: pages * PAGE,
        physical_pages: u32::try_from(pages * FRAMES).unwrap_or(u32::MAX),
        gpu_optimal_limit: gpu_optimal,
        ..WorkingSet::default()
    };
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if ASKED
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .is_multiple_of(1024)
    {
        note(format!(
            "xmem XMemGetWorkingSetStatistics({which:#x}): limit {} MiB, used {} MiB",
            out.title_limit >> 20,
            out.title_used >> 20
        ));
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn word(at: usize) -> u64 {
        unsafe { std::ptr::read_volatile(at as *const u64) }
    }
    unsafe fn set(at: usize, v: u64) {
        unsafe { std::ptr::write_volatile(at as *mut u64, v) }
    }

    /// Reserve, allocate, map, write, remap part of a view, alias a page, unmap, release.
    #[test]
    fn physical_pages_map_remap_alias_and_unmap() {
        unsafe {
            let base = virtual_alloc(0, 16 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert_ne!(base, 0);
            assert!(base >= 1 << 32 && base + 16 * PAGE < 1 << 40, "{base:#x}");
            let mut count = 8usize;
            let mut pages = [0usize; 8];
            assert_eq!(allocate_physical_pages(0, &mut count, pages.as_mut_ptr()), 1);
            assert_eq!(count, 8);
            assert!(pages.iter().all(|p| p % FRAMES == 0 && *p != 0));

            // Pages 0-3 at base, pages 4-7 at base + 4 pages: two views.
            assert_eq!(map_physical_pages(base, 4, pages.as_ptr()), base);
            assert_eq!(
                map_physical_pages(base + 4 * PAGE, 4, pages[4..].as_ptr()),
                base + 4 * PAGE
            );
            for i in 0..8 {
                set(base + i * PAGE, 100 + i as u64);
            }
            // Page 6 over the second page of the first view: that view is cut in three.
            assert_eq!(
                map_physical_pages(base + PAGE, 1, [pages[6]].as_ptr()),
                base + PAGE
            );
            assert_eq!(word(base), 100);
            assert_eq!(word(base + PAGE), 106);
            assert_eq!(word(base + 2 * PAGE), 102);
            // Page 6 is now at two addresses: a write through one shows through the other.
            set(base + 6 * PAGE + 8, 0xfeed);
            assert_eq!(word(base + PAGE + 8), 0xfeed);
            // Page 1, unmapped by the remap, kept its contents: map it again elsewhere.
            assert_eq!(
                map_physical_pages(base + 10 * PAGE, 1, [pages[1]].as_ptr()),
                base + 10 * PAGE
            );
            assert_eq!(word(base + 10 * PAGE), 101);
            // Scatter: page 3 at base + 12, then unmap base + 12.
            assert_eq!(
                map_physical_pages_scatter([base + 12 * PAGE].as_ptr(), 1, [pages[3]].as_ptr()),
                1
            );
            assert_eq!(word(base + 12 * PAGE), 103);
            assert_eq!(
                map_physical_pages_scatter([base + 12 * PAGE].as_ptr(), 1, [0usize].as_ptr()),
                1
            );
            // Unmap everything and release the reservation.
            assert_eq!(map_physical_pages(base, 16, std::ptr::null()), base);
            assert_eq!(free_physical_pages(8, pages.as_ptr()), 1);
            assert_eq!(virtual_free(base, 0, MEM_RELEASE), 1);
        }
    }

    /// Two physical allocations mapped side by side (two views, as the title's descriptor
    /// heap is three), made one view with their bytes: one allocation to Windows, and the
    /// title's page numbers still map and unmap the same bytes.
    #[test]
    fn views_side_by_side_become_one_with_their_bytes() {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        unsafe {
            let base = virtual_alloc(0, 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert_ne!(base, 0);
            let (mut a, mut b) = (2usize, 2usize);
            let (mut pa, mut pb) = ([0usize; 2], [0usize; 2]);
            assert_eq!(allocate_physical_pages(0, &mut a, pa.as_mut_ptr()), 1);
            assert_eq!(allocate_physical_pages(0, &mut b, pb.as_mut_ptr()), 1);
            assert_eq!(map_physical_pages(base, 2, pa.as_ptr()), base);
            assert_eq!(
                map_physical_pages(base + 2 * PAGE, 2, pb.as_ptr()),
                base + 2 * PAGE
            );
            for i in 0..4 {
                set(base + i * PAGE + 16, 500 + i as u64);
            }
            let allocation = |at: usize| {
                let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                VirtualQuery(at as *const _, &mut info, size_of_val(&info));
                info.AllocationBase as usize
            };
            assert_ne!(allocation(base), allocation(base + 2 * PAGE), "two views before");
            assert!(make_one_view(base, 4 * PAGE));
            assert_eq!(allocation(base), allocation(base + 3 * PAGE), "one view after");
            for i in 0..4 {
                assert_eq!(word(base + i * PAGE + 16), 500 + i as u64);
            }
            // The title's number for its third page maps the same bytes elsewhere.
            assert_eq!(
                map_physical_pages(base + 6 * PAGE, 1, [pb[0]].as_ptr()),
                base + 6 * PAGE
            );
            assert_eq!(word(base + 6 * PAGE + 16), 502);
            set(base + 6 * PAGE + 24, 0xbeef);
            assert_eq!(
                word(base + 2 * PAGE + 24),
                0xbeef,
                "the same page at both addresses"
            );
            // An aliased range is refused.
            assert!(!make_one_view(base + 2 * PAGE, 2 * PAGE));
            assert_eq!(map_physical_pages(base, 8, std::ptr::null()), base);
            assert_eq!(free_physical_pages(2, pa.as_ptr()), 1);
            assert_eq!(free_physical_pages(2, pb.as_ptr()), 1);
            assert_eq!(virtual_free(base, 0, MEM_RELEASE), 1);
        }
    }

    /// The console queue's page mapping copies: pages of a pool seen again at another address
    /// (the same bytes both ways), one page repeated, and pages unmapped again.
    #[test]
    fn pool_pages_are_aliased_and_unmapped() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
        unsafe {
            let pool = virtual_alloc(0, 2 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            let heap = virtual_alloc(0, 4 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert!(pool != 0 && heap != 0);
            let mut n = 2usize;
            let mut pages = [0usize; 2];
            assert_eq!(allocate_physical_pages(0, &mut n, pages.as_mut_ptr()), 1);
            assert_eq!(map_physical_pages(pool, 2, pages.as_ptr()), pool);
            set(pool + 8, 0x1111);
            set(pool + PAGE + 8, 0x2222);
            // The pool's two pages at the heap's start, then its first page twice after them.
            assert!(alias_pages(heap, &[pool, pool + PAGE]));
            assert!(alias_pages(heap + 2 * PAGE, &[pool, pool]));
            assert_eq!(word(heap + 8), 0x1111);
            assert_eq!(word(heap + PAGE + 8), 0x2222);
            assert_eq!(word(heap + 3 * PAGE + 8), 0x1111);
            set(heap + 2 * PAGE + 16, 0x3333);
            assert_eq!(word(pool + 16), 0x3333, "the same page at both addresses");
            // A source with no physical page is refused, the heap left as it was.
            assert!(!alias_pages(heap, &[heap + 4 * PAGE]));
            assert_eq!(word(heap + 8), 0x1111);
            // Unmapped: no longer committed; the pool keeps its bytes.
            assert!(unmap_pages(heap, 4));
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(heap as *const _, &mut info, size_of_val(&info));
            assert_ne!(info.State, MEM_COMMIT);
            assert_eq!(word(pool + PAGE + 8), 0x2222);
            assert_eq!(map_physical_pages(pool, 2, std::ptr::null()), pool);
            assert_eq!(free_physical_pages(2, pages.as_ptr()), 1);
            assert_eq!(virtual_free(pool, 0, MEM_RELEASE), 1);
            assert_eq!(virtual_free(heap, 0, MEM_RELEASE), 1);
        }
    }

    /// The title's own placeholder, as its graphics start-up uses one: reserved as a
    /// placeholder, split with `VirtualFree`, filled with placeholders for physical pages at
    /// fixed addresses, then mapped.
    #[test]
    fn the_titles_own_placeholder_is_split_filled_and_mapped() {
        unsafe {
            let base = virtual_alloc(0, 8 * PAGE, MEM_RESERVE | RESERVE_PLACEHOLDER, 0x7, 0x1);
            assert_ne!(base, 0);
            // The front two pages split off, as the title does before filling them.
            assert_eq!(virtual_free(base, 2 * PAGE, MEM_RELEASE | PRESERVE), 1);
            let fill = MEM_RESERVE | REPLACE_PLACEHOLDER | PAGES_64K;
            assert_eq!(virtual_alloc(base, 2 * PAGE, fill, 0x27, 0x1004), base);
            assert_eq!(
                virtual_alloc(base + 2 * PAGE, 6 * PAGE, fill, 0x27, 0x2404),
                base + 2 * PAGE
            );
            let mut count = 6usize;
            let mut pages = [0usize; 6];
            assert_eq!(allocate_physical_pages(0x280, &mut count, pages.as_mut_ptr()), 1);
            assert_eq!(
                map_physical_pages(base + 2 * PAGE, 6, pages.as_ptr()),
                base + 2 * PAGE
            );
            set(base + 7 * PAGE, 77);
            assert_eq!(word(base + 7 * PAGE), 77);
            assert_eq!(
                map_physical_pages(base + 2 * PAGE, 6, std::ptr::null()),
                base + 2 * PAGE
            );
            assert_eq!(free_physical_pages(6, pages.as_ptr()), 1);
            assert_eq!(virtual_free(base, 0, MEM_RELEASE), 1);
        }
    }

    #[test]
    fn unknown_pages_and_misaligned_addresses_fail() {
        unsafe {
            let base = virtual_alloc(0, 4 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert_ne!(base, 0);
            assert_eq!(map_physical_pages(base, 1, [0x7fff_fff0usize].as_ptr()), 0);
            assert_eq!(map_physical_pages(base + 1, 1, std::ptr::null()), 0);
            assert_eq!(virtual_free(base, 0, MEM_RELEASE), 1);
        }
    }

    #[test]
    fn committed_memory_inside_a_reservation() {
        unsafe {
            let base = virtual_alloc(0, 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert_ne!(base, 0);
            let at = virtual_alloc(
                base + 2 * PAGE,
                2 * PAGE,
                MEM_COMMIT | PAGES_64K,
                0,
                PAGE_READWRITE,
            );
            assert_eq!(at, base + 2 * PAGE);
            set(at, 5);
            assert_eq!(word(at), 5);
            assert_eq!(virtual_free(base, 0, MEM_RELEASE), 1);
        }
    }

    #[test]
    fn the_default_allocator_aligns_and_frees() {
        unsafe {
            for log2 in [4u64, 6, 12] {
                let at = alloc_default(100, log2 << ALIGNMENT_SHIFT);
                assert_ne!(at, 0);
                assert_eq!(at % (1 << log2), 0);
                free_default(at, log2 << ALIGNMENT_SHIFT);
            }
            let low = alloc_default(4096, ALLOC_32BIT);
            assert!(low != 0 && low < 1 << 32);
            free_default(low, ALLOC_32BIT);
        }
    }

    #[test]
    fn address_ranges_follow_the_flags() {
        assert_eq!(address_range(ADDRESS_32BIT), (0x1_0000, u32::MAX as usize));
        assert_eq!(address_range(0), (1 << 32, (1 << 40) - 1));
        assert_eq!(address_range(1 << 12), (1 << 32, (1 << 46) - 1));
    }
}
