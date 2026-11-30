//! The title's implicit thread-local storage.
//!
//! x64 code reaches its thread-local variables through `gs:[0x58]`, the thread's array of
//! TLS blocks (one per module with TLS, indexed by the module's `_tls_index`). The title is
//! not a module Windows loaded, so Windows keeps no entry for it. ArcLab loads a small DLL
//! whose only content is a TLS directory carrying the title's template
//! ([`crate::tls_dll`]): Windows gives that DLL an index, and every thread, present and
//! future, its own copy of the title's template, kept through any later module load.
//!
//! An executable's code does not read `_tls_index`: an exe always has index 0, so the
//! compiler loads the array (`mov r64, gs:[0x58]`) and reads its first entry. The title
//! does this 53,246 times; at index 0 those reads reached ArcLab's own block and wrote the
//! title's thread-locals over it (the -1 object pointer of the first milestone-2 runs).
//! [`redirect_loads`] turns each such load into a call to a thunk that yields the address
//! of the DLL's entry instead, and the title's `_tls_index` (which C runtime code reads and
//! adds) is set to 0. The technique is the VIctory projects' (`victory-loader/src/tls.rs`);
//! this is ArcLab's own implementation.
//!
//! An earlier version replaced each title thread's TLS array with a copy one entry longer.
//! Windows keeps those arrays in its own format: when it rebuilt them, the process heap was
//! corrupted (`STATUS_HEAP_CORRUPTION` 0.13 s into the title's start-up, the array pointer
//! left dangling). Hence the DLL.

use std::arch::asm;
use std::path::Path;

use arclab_image::{Image, dir};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::LoadError;
use crate::map::Mapped;

/// The title's TLS: the index its DLL got, its template's size, and its callbacks.
#[derive(Debug, Clone)]
pub struct TitleTls {
    pub index: u32,
    /// The template's size in bytes (initialized data and zero fill).
    pub size: usize,
    /// The TLS callbacks' addresses (relocated).
    pub callbacks: Vec<usize>,
    /// How many loads of the TLS array in the title's code now go through a thunk.
    pub redirected: usize,
}

impl TitleTls {
    /// Calls each TLS callback with `reason` (1: process attach, 2: thread attach).
    ///
    /// # Safety
    /// Runs title code.
    pub unsafe fn run_callbacks(&self, base: usize, reason: u32) {
        for &callback in &self.callbacks {
            // SAFETY: a TLS callback of the mapped title (PIMAGE_TLS_CALLBACK).
            let f: unsafe extern "system" fn(usize, u32, usize) = unsafe { std::mem::transmute(callback) };
            unsafe { f(base, reason, 0) };
        }
    }
}

/// The calling thread's TLS array (`gs:[0x58]`).
///
/// # Safety
/// Reads the thread environment block.
pub unsafe fn tls_array() -> *mut usize {
    let p: usize;
    // SAFETY: gs points to the thread environment block on x64 Windows.
    unsafe { asm!("mov {}, gs:[0x58]", out(reg) p, options(nostack, readonly, preserves_flags)) };
    p as *mut usize
}

/// Reads the title's TLS directory from the mapped image (its addresses relocated), loads a
/// DLL carrying its template (written into `dir`), sets the title's `_tls_index` to 0 and
/// redirects its loads of the TLS array to the DLL's entry.
/// The TLS of one of the title's libraries: a DLL's code reads its `_tls_index`, so the slot
/// Windows gives the TLS DLL carrying the library's template (written into `dir`) goes there,
/// and no load is redirected. Its callbacks are returned to run as the library's.
pub fn prepare_library(
    image: &Image,
    mapped: &Mapped,
    dir_for_dll: &Path,
) -> Result<Option<TitleTls>, LoadError> {
    let Some(d) = image.directory(dir::TLS) else {
        return Ok(None);
    };
    let field = |offset: u32| {
        mapped
            .read_u64(d.rva + offset)
            .ok_or(LoadError::Layout("the TLS directory"))
    };
    let (start, end, index_va, callbacks_va) = (field(0)?, field(8)?, field(16)?, field(24)?);
    let last = field(32)?;
    let zero_fill = (last & 0xffff_ffff) as u32;
    let characteristics = (last >> 32) as u32;
    let rva = |va: u64, what| mapped.rva_of(va as usize).ok_or(LoadError::Layout(what));
    let template = if end > start {
        let at = rva(start, "the TLS template")?;
        rva(end - 1, "the TLS template")?;
        // SAFETY: inside the mapped image (checked by `rva_of` on both ends).
        unsafe { std::slice::from_raw_parts(mapped.at(at) as *const u8, (end - start) as usize) }.to_vec()
    } else {
        Vec::new()
    };
    let index = crate::tls_dll::load(dir_for_dll, &template, zero_fill, characteristics)?;
    if !mapped.write(rva(index_va, "the TLS index")?, index) {
        return Err(LoadError::Layout("the TLS index"));
    }
    let mut callbacks = Vec::new();
    if callbacks_va != 0 {
        let first = rva(callbacks_va, "the TLS callbacks")?;
        for k in 0..1024 {
            match mapped.read_u64(first + 8 * k) {
                Some(0) | None => break,
                Some(callback) => callbacks.push(callback as usize),
            }
        }
    }
    Ok(Some(TitleTls {
        index,
        size: template.len() + zero_fill as usize,
        callbacks,
        redirected: 0,
    }))
}

pub fn prepare(image: &Image, mapped: &Mapped, dir_for_dll: &Path) -> Result<Option<TitleTls>, LoadError> {
    let Some(d) = image.directory(dir::TLS) else {
        return Ok(None);
    };
    let field = |offset: u32| {
        mapped
            .read_u64(d.rva + offset)
            .ok_or(LoadError::Layout("the TLS directory"))
    };
    let (start, end, index_va, callbacks_va) = (field(0)?, field(8)?, field(16)?, field(24)?);
    let last = field(32)?;
    let zero_fill = (last & 0xffff_ffff) as u32;
    let characteristics = (last >> 32) as u32;
    let rva = |va: u64, what| mapped.rva_of(va as usize).ok_or(LoadError::Layout(what));
    let template = if end > start {
        let at = rva(start, "the TLS template")?;
        rva(end - 1, "the TLS template")?;
        // SAFETY: inside the mapped image (checked by `rva_of` on both ends).
        unsafe { std::slice::from_raw_parts(mapped.at(at) as *const u8, (end - start) as usize) }.to_vec()
    } else {
        Vec::new()
    };
    let index = crate::tls_dll::load(dir_for_dll, &template, zero_fill, characteristics)?;
    // Code that reads `_tls_index` adds it to the redirected array pointer: 0.
    if !mapped.write(rva(index_va, "the TLS index")?, 0u32) {
        return Err(LoadError::Layout("the TLS index"));
    }
    let redirected = redirect_loads(image, mapped, index)?;
    let mut callbacks = Vec::new();
    if callbacks_va != 0 {
        let first = rva(callbacks_va, "the TLS callbacks")?;
        for k in 0..1024 {
            match mapped.read_u64(first + 8 * k) {
                Some(0) | None => break,
                Some(callback) => callbacks.push(callback as usize),
            }
        }
    }
    Ok(Some(TitleTls {
        index,
        size: template.len() + zero_fill as usize,
        callbacks,
        redirected,
    }))
}

/// `mov r64, gs:[0x58]`: `65 REX.W[R] 8B ModRM(00 reg 100) 25 58 00 00 00`, nine bytes.
const LOAD_LEN: usize = 9;
/// Bytes between thunks.
const THUNK_STRIDE: usize = 32;

/// The load of the TLS array into register `reg` (0-15: rax, rcx, rdx, rbx, rsp, rbp, rsi,
/// rdi, r8-r15).
pub(crate) fn load_bytes(reg: u8) -> [u8; LOAD_LEN] {
    [
        0x65,
        0x48 | ((reg >> 3) << 2),
        0x8b,
        0x04 | ((reg & 7) << 3),
        0x25,
        0x58,
        0,
        0,
        0,
    ]
}

/// The register a load of the TLS array at `code[at..]` fills, if one starts there.
pub(crate) fn load_at(code: &[u8], at: usize) -> Option<u8> {
    let b = code.get(at..at + LOAD_LEN)?;
    let rex = b[1];
    if b[0] != 0x65 || (rex != 0x48 && rex != 0x4c) || b[2] != 0x8b || b[3] & 0xc7 != 0x04 {
        return None;
    }
    if b[4..] != [0x25, 0x58, 0, 0, 0] {
        return None;
    }
    Some(((b[3] >> 3) & 7) | if rex == 0x4c { 8 } else { 0 })
}

/// The thunk for register `reg`: the load itself, then `lea reg, [reg + offset]` (which
/// leaves the flags alone, as the load does), then `ret`.
pub(crate) fn thunk_bytes(reg: u8, offset: u32) -> Vec<u8> {
    let mut code = load_bytes(reg).to_vec();
    let ext = reg >> 3;
    code.extend([0x48 | (ext << 2) | ext, 0x8d, 0x80 | ((reg & 7) << 3) | (reg & 7)]);
    if reg & 7 == 4 {
        code.push(0x24); // rsp and r12 as a base need a SIB byte
    }
    code.extend(offset.to_le_bytes());
    code.push(0xc3);
    code
}

/// Rewrites the loads in `code` (which starts at address `start`) into calls to the thunks
/// at `thunks` (one every [`THUNK_STRIDE`] bytes, by register). Returns how many it
/// rewrote; `None` if a thunk is beyond a 32-bit call's reach.
pub(crate) fn rewrite(code: &mut [u8], start: usize, thunks: usize) -> Option<usize> {
    let mut count = 0;
    let mut at = 0;
    while at + LOAD_LEN <= code.len() {
        let Some(reg) = load_at(code, at) else {
            at += 1;
            continue;
        };
        let target = (thunks + THUNK_STRIDE * usize::from(reg)) as i64;
        let next = (start + at + 5) as i64;
        let rel = i32::try_from(target - next).ok()?;
        code[at] = 0xe8; // call rel32
        code[at + 1..at + 5].copy_from_slice(&rel.to_le_bytes());
        code[at + 5..at + LOAD_LEN].copy_from_slice(&[0x0f, 0x1f, 0x40, 0x00]); // 4-byte nop
        count += 1;
        at += LOAD_LEN;
    }
    Some(count)
}

/// A page of thunks within a 32-bit call's reach of the image (below it first).
fn thunk_page_near(base: usize, size: usize) -> Option<usize> {
    let step = 0x1_0000;
    let above = (base + size).next_multiple_of(step);
    for k in 1..8192 {
        let candidates = [base.checked_sub(k * step), Some(above + (k - 1) * step)];
        for at in candidates.into_iter().flatten() {
            // SAFETY: a plain allocation at a chosen address; refused if taken.
            let got = unsafe { VirtualAlloc(at as *const _, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            if !got.is_null() {
                return Some(got as usize);
            }
        }
    }
    None
}

/// Turns every load of the TLS array in the image's executable sections into a call to a
/// thunk that yields the address of entry `index` instead of the array's start. Runs while
/// the image is still writable.
pub fn redirect_loads(image: &Image, mapped: &Mapped, index: u32) -> Result<usize, LoadError> {
    let page = thunk_page_near(mapped.base(), mapped.size())
        .ok_or(LoadError::Layout("no room for TLS thunks near the image"))?;
    for reg in 0..16u8 {
        let code = thunk_bytes(reg, index * 8);
        // SAFETY: inside the page just allocated (16 thunks of at most 21 bytes, 32 apart).
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                (page + THUNK_STRIDE * usize::from(reg)) as *mut u8,
                code.len(),
            )
        };
    }
    let mut old = 0;
    // SAFETY: the page just written.
    unsafe {
        if VirtualProtect(page as *const _, 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            return Err(crate::system("make the TLS thunks executable"));
        }
    }
    let mut total = 0;
    for s in image
        .sections
        .iter()
        .filter(|s| s.characteristics & arclab_image::Section::EXECUTE != 0)
    {
        let len = (s.virtual_size.min(s.raw_size)) as usize;
        let start = mapped.at(s.virtual_address);
        if s.virtual_address as usize + len > mapped.size() {
            return Err(LoadError::Layout("a code section lies outside the image"));
        }
        // SAFETY: the section's bytes in the mapped image, still writable, no title code
        // running yet.
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        total += rewrite(code, start, page).ok_or(LoadError::Layout("TLS thunks out of reach"))?;
    }
    // SAFETY: the image's range in this process.
    unsafe { FlushInstructionCache(GetCurrentProcess(), mapped.base() as *const _, mapped.size()) };
    Ok(total)
}
