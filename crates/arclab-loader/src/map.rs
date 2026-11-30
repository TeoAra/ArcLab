//! The title's image in this process's memory.

use std::ffi::c_void;

use arclab_image::{Image, Section, dir};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, RtlAddFunctionTable,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, PAGE_READONLY,
    PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::{LoadError, reloc, system};

/// A mapped image. The memory is never freed: the title's code may run until the process
/// ends.
#[derive(Debug)]
pub struct Mapped {
    base: usize,
    size: usize,
    /// The base the image was linked for.
    pub preferred: usize,
    /// Addresses changed because the image could not have its preferred base.
    pub relocations: u32,
}

impl Mapped {
    /// Where the image starts.
    pub fn base(&self) -> usize {
        self.base
    }

    /// How many bytes it spans.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The RVA of an address inside the image.
    pub fn rva_of(&self, address: usize) -> Option<u32> {
        (self.base..self.base + self.size)
            .contains(&address)
            .then(|| (address - self.base) as u32)
    }

    /// The address of an RVA.
    pub fn at(&self, rva: u32) -> usize {
        self.base + rva as usize
    }

    /// Reads a little-endian `u64` at `rva` (`None` outside the image).
    pub fn read_u64(&self, rva: u32) -> Option<u64> {
        let rva = rva as usize;
        (rva + 8 <= self.size).then(|| {
            // SAFETY: inside the committed image; the title does not run yet while the loader
            // reads, or the read is of data it does not change (TLS directory, tables).
            unsafe { std::ptr::read_unaligned((self.base + rva) as *const u64) }
        })
    }

    /// Writes a little-endian value at `rva` (`false` outside the image).
    pub fn write<T: Copy>(&self, rva: u32, value: T) -> bool {
        let rva = rva as usize;
        if rva + size_of::<T>() > self.size {
            return false;
        }
        // SAFETY: inside the committed, still writable image (before `protect`).
        unsafe { std::ptr::write_unaligned((self.base + rva) as *mut T, value) };
        true
    }

    /// Sets each section's protection from its characteristics (after imports are bound),
    /// and the headers' to read-only.
    pub fn protect(&self, image: &Image) -> Result<(), LoadError> {
        let mut old: PAGE_PROTECTION_FLAGS = 0;
        let headers = image.header.size_of_headers as usize;
        // SAFETY: ranges inside the committed image.
        unsafe {
            if VirtualProtect(
                self.base as *const c_void,
                headers.max(1),
                PAGE_READONLY,
                &mut old,
            ) == 0
            {
                return Err(system("protect the image headers"));
            }
            for s in &image.sections {
                let size = s.mapped_size() as usize;
                if size == 0 || s.virtual_address as usize + size > self.size {
                    continue;
                }
                let at = (self.base + s.virtual_address as usize) as *const c_void;
                if VirtualProtect(at, size, protection(s), &mut old) == 0 {
                    return Err(system("protect a section"));
                }
            }
            FlushInstructionCache(GetCurrentProcess(), self.base as *const c_void, self.size);
        }
        Ok(())
    }

    /// Registers the image's unwind data (`.pdata`), so that exceptions and C++ throws can
    /// pass through its code. Returns how many functions it describes.
    pub fn register_unwind(&self, image: &Image) -> Result<u32, LoadError> {
        let Some(d) = image.directory(dir::EXCEPTION) else {
            return Ok(0);
        };
        let count = d.size / size_of::<IMAGE_RUNTIME_FUNCTION_ENTRY>() as u32;
        if d.rva as usize + d.size as usize > self.size {
            return Err(LoadError::Layout(
                "the exception directory lies outside the image",
            ));
        }
        // SAFETY: the table lies in the mapped image, which is never freed.
        let ok = unsafe {
            RtlAddFunctionTable(
                (self.base + d.rva as usize) as *const IMAGE_RUNTIME_FUNCTION_ENTRY,
                count,
                self.base as u64,
            )
        };
        if !ok {
            return Err(system("register the image's unwind data"));
        }
        Ok(count)
    }
}

/// A section's page protection: what its characteristics allow, at least readable.
fn protection(s: &Section) -> PAGE_PROTECTION_FLAGS {
    let execute = s.characteristics & Section::EXECUTE != 0;
    let write = s.characteristics & Section::WRITE != 0;
    match (execute, write) {
        (true, true) => PAGE_EXECUTE_READWRITE,
        (true, false) => PAGE_EXECUTE_READ,
        (false, true) => PAGE_READWRITE,
        (false, false) => PAGE_READONLY,
    }
}

/// Maps the image: reserves and commits its size at its preferred base (anywhere else if
/// that is taken), copies the headers and sections, and applies base relocations if it
/// moved. Everything stays writable until [`Mapped::protect`].
pub fn map(image: &Image) -> Result<Mapped, LoadError> {
    let size = image.header.size_of_image as usize;
    let preferred = usize::try_from(image.header.image_base).map_err(|_| LoadError::Layout("image base"))?;
    if size == 0 {
        return Err(LoadError::Layout("size of image is zero"));
    }
    // SAFETY: plain reservations; the result is checked.
    let mut base = unsafe {
        VirtualAlloc(
            preferred as *const c_void,
            size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if base.is_null() {
        base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    }
    if base.is_null() {
        return Err(system("reserve memory for the image"));
    }
    let base = base as usize;
    // SAFETY: `size` bytes were just committed at `base`, readable and writable, and nothing
    // else refers to them yet.
    let memory = unsafe { std::slice::from_raw_parts_mut(base as *mut u8, size) };
    let file = image.bytes();

    let headers = (image.header.size_of_headers as usize).min(file.len()).min(size);
    memory[..headers].copy_from_slice(&file[..headers]);
    for s in &image.sections {
        let va = s.virtual_address as usize;
        let start = s.raw_offset as usize;
        // What the file holds of the section, no more than it spans once mapped.
        let len = (s.raw_size.min(s.mapped_size()) as usize).min(file.len().saturating_sub(start));
        if len == 0 {
            continue;
        }
        let dest = memory
            .get_mut(va..va + len)
            .ok_or(LoadError::Layout("a section lies outside the image"))?;
        dest.copy_from_slice(&file[start..start + len]);
    }

    let delta = (base as u64).wrapping_sub(preferred as u64);
    let relocations = if delta != 0 {
        reloc::apply(image, memory, delta)?
    } else {
        0
    };
    Ok(Mapped {
        base,
        size,
        preferred,
        relocations,
    })
}
