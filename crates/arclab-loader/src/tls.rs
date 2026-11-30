//! The title's implicit thread-local storage.
//!
//! x64 code reaches its thread-local variables through `gs:[0x58]`, the thread's array of
//! TLS blocks (one per module with TLS, indexed by the module's `_tls_index`). Windows fills
//! that array for the modules it loaded; the title is not one of them. ArcLab gives the
//! title the next free index, writes it into the title's `_tls_index`, and on each thread
//! that runs title code replaces the array with a copy one entry longer whose last entry is
//! that thread's copy of the title's TLS template.
//!
//! Windows frees a thread's array when the thread ends, expecting the one it allocated:
//! freeing ArcLab's copy corrupted the process heap (`STATUS_HEAP_CORRUPTION` in this
//! crate's TLS test). So [`restore`] puts the thread's own array back before the thread
//! ends; the copy is left allocated.
//!
//! Known limit: when Windows later loads another module with TLS it rebuilds every thread's
//! array, without the title's entry. At milestone 1 the title loads no modules.

use std::arch::asm;
use std::cell::Cell;

use arclab_image::{Image, dir};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Memory::{GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::LoadError;
use crate::map::Mapped;

/// The title's TLS: its index, template and callbacks.
#[derive(Debug, Clone)]
pub struct TitleTls {
    pub index: u32,
    template: Vec<u8>,
    zero_fill: usize,
    align: usize,
    /// The TLS callbacks' addresses (relocated).
    pub callbacks: Vec<usize>,
}

impl TitleTls {
    /// The template's size in bytes (initialized data and zero fill).
    pub fn size(&self) -> usize {
        self.template.len() + self.zero_fill
    }

    /// A TLS set-up from parts (for tests).
    pub fn from_parts(index: u32, template: Vec<u8>, zero_fill: usize) -> Self {
        TitleTls {
            index,
            template,
            zero_fill,
            align: 16,
            callbacks: Vec::new(),
        }
    }

    /// Gives the calling thread its own copy of the template. Must run on the thread before
    /// any title code does.
    ///
    /// # Safety
    /// Replaces the thread's TLS array; no other code may hold a pointer into the old one
    /// while this runs (it is left in place, never freed).
    pub unsafe fn attach(&self) -> Result<usize, LoadError> {
        let index = self.index as usize;
        // SAFETY: reads the calling thread's TLS array pointer.
        let old = unsafe { tls_array() };
        // SAFETY: the process heap; sizes checked below.
        let heap = unsafe { GetProcessHeap() };
        let array = unsafe { HeapAlloc(heap, HEAP_ZERO_MEMORY, (index + 1) * 8) } as *mut usize;
        let raw = unsafe { HeapAlloc(heap, HEAP_ZERO_MEMORY, self.size() + self.align) } as usize;
        if array.is_null() || raw == 0 {
            return Err(LoadError::Layout(
                "no memory for the title's thread-local storage",
            ));
        }
        let block = (raw + self.align - 1) & !(self.align - 1);
        // SAFETY: the old array has an entry for each module with TLS, and `index` is their
        // count; the new array and block were just allocated with room for what is written.
        unsafe {
            for i in 0..index {
                *array.add(i) = if old.is_null() { 0 } else { *old.add(i) };
            }
            std::ptr::copy_nonoverlapping(self.template.as_ptr(), block as *mut u8, self.template.len());
            *array.add(index) = block;
            // Remember the thread's own array (once: a second attach keeps the first).
            if OWN_ARRAY.get() == 0 {
                OWN_ARRAY.set(old as usize);
            }
            set_tls_array(array);
        }
        Ok(block)
    }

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

thread_local! {
    /// The array Windows allocated for this thread, while ArcLab's copy is installed.
    static OWN_ARRAY: Cell<usize> = const { Cell::new(0) };
}

/// Puts back the calling thread's own TLS array if [`TitleTls::attach`] replaced it. Call
/// before the thread ends; title code must not run on it afterwards.
pub fn restore() {
    let own = OWN_ARRAY.replace(0);
    if own != 0 {
        // SAFETY: the array Windows allocated for this thread, with every module's entry.
        unsafe { set_tls_array(own as *mut usize) };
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

/// Replaces the calling thread's TLS array.
///
/// # Safety
/// The array must hold an entry for every module with TLS.
unsafe fn set_tls_array(array: *mut usize) {
    // SAFETY: as the caller ensures.
    unsafe { asm!("mov gs:[0x58], {}", in(reg) array, options(nostack, preserves_flags)) };
}

/// Reads the title's TLS directory from the mapped image (its addresses relocated), gives
/// it the next free index and writes that into the title's `_tls_index`.
pub fn prepare(image: &Image, mapped: &Mapped) -> Result<Option<TitleTls>, LoadError> {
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
    let zero_fill = (last & 0xffff_ffff) as usize;
    let characteristics = (last >> 32) as u32;
    let align = match (characteristics >> 20) & 0xf {
        0 => 16,
        n => (1usize << (n - 1)).max(16),
    };
    let rva = |va: u64, what| mapped.rva_of(va as usize).ok_or(LoadError::Layout(what));
    let template = if end > start {
        let at = rva(start, "the TLS template")?;
        // SAFETY: inside the mapped image (checked by `rva_of` on both ends).
        rva(end - 1, "the TLS template")?;
        unsafe { std::slice::from_raw_parts(mapped.at(at) as *const u8, (end - start) as usize) }.to_vec()
    } else {
        Vec::new()
    };
    let index = next_index();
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
        template,
        zero_fill,
        align,
        callbacks,
    }))
}

/// The first TLS index no loaded module uses: one past the largest `_tls_index` of the
/// modules Windows loaded.
pub fn next_index() -> u32 {
    let mut modules: Vec<HMODULE> = vec![std::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // SAFETY: a buffer of the size given.
    let ok = unsafe {
        K32EnumProcessModules(
            GetCurrentProcess(),
            modules.as_mut_ptr(),
            (modules.len() * 8) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return 0;
    }
    modules.truncate((needed as usize / 8).min(modules.len()));
    modules
        .iter()
        .filter_map(|&m| module_tls_index(m as usize))
        .map(|i| i + 1)
        .max()
        .unwrap_or(0)
}

/// The `_tls_index` of a loaded module, if it has TLS.
fn module_tls_index(base: usize) -> Option<u32> {
    // SAFETY: a module Windows mapped: its headers and TLS directory are readable.
    unsafe {
        let read32 = |at: usize| std::ptr::read_unaligned(at as *const u32);
        let read64 = |at: usize| std::ptr::read_unaligned(at as *const u64);
        if std::ptr::read_unaligned(base as *const u16) != 0x5a4d {
            return None;
        }
        let pe = base + read32(base + 0x3c) as usize;
        let opt = pe + 24;
        if std::ptr::read_unaligned(opt as *const u16) != 0x20b || read32(opt + 108) <= dir::TLS as u32 {
            return None;
        }
        let tls = read32(opt + 112 + 8 * dir::TLS);
        if tls == 0 {
            return None;
        }
        let index_va = read64(base + tls as usize + 16);
        (index_va != 0).then(|| read32(index_va as usize))
    }
}
