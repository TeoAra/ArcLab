//! Reads a title's executable image: the PE32+ (x64) file the Xbox Series build ships
//! (`game_scarlett_master.exe`).
//!
//! Written from Microsoft's public PE/COFF specification. Every read is bounds-checked:
//! a malformed or truncated file gives an [`ImageError`], never a panic, so the reader
//! can be pointed at anything.
//!
//! What it gives: the headers ([`Header`]), the sections ([`Section`]), and the tables a
//! loader needs (imports, delay-loaded imports, exports, thread-local storage, base
//! relocations) in [`tables`].

use std::fmt;

pub mod tables;

#[cfg(test)]
mod tests;

/// `IMAGE_FILE_MACHINE_AMD64`.
pub const MACHINE_X64: u16 = 0x8664;
/// The optional header's magic for PE32+.
const PE32_PLUS: u16 = 0x20b;

/// What went wrong reading an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// The file ends before `what`, which needs bytes up to `at`.
    Truncated { what: &'static str, at: usize },
    /// `what` does not carry its signature.
    BadSignature { what: &'static str },
    /// A valid image of a kind this reader does not handle.
    Unsupported { what: &'static str, value: u32 },
    /// An RVA whose bytes no section holds in the file.
    UnmappedRva { what: &'static str, rva: u32 },
    /// A table longer than any image has: a damaged file.
    TooLong { what: &'static str },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::Truncated { what, at } => write!(f, "the file ends before {what} (byte {at:#x})"),
            ImageError::BadSignature { what } => write!(f, "{what} has no valid signature"),
            ImageError::Unsupported { what, value } => write!(f, "unsupported {what}: {value:#x}"),
            ImageError::UnmappedRva { what, rva } => write!(f, "{what} at RVA {rva:#x} is not in the file"),
            ImageError::TooLong { what } => write!(f, "{what} is longer than any image has"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Indices of the optional header's data directories.
pub mod dir {
    pub const EXPORT: usize = 0;
    pub const IMPORT: usize = 1;
    pub const RESOURCE: usize = 2;
    pub const EXCEPTION: usize = 3;
    pub const SECURITY: usize = 4;
    pub const BASE_RELOCATION: usize = 5;
    pub const DEBUG: usize = 6;
    pub const TLS: usize = 9;
    pub const LOAD_CONFIG: usize = 10;
    pub const IAT: usize = 12;
    pub const DELAY_IMPORT: usize = 13;

    /// A directory's name, for listings.
    pub fn name(index: usize) -> &'static str {
        const NAMES: [&str; 16] = [
            "export",
            "import",
            "resource",
            "exception",
            "security",
            "base relocation",
            "debug",
            "architecture",
            "global pointer",
            "thread-local storage",
            "load config",
            "bound import",
            "import address table",
            "delay import",
            "CLR runtime",
            "reserved",
        ];
        NAMES.get(index).copied().unwrap_or("unknown")
    }
}

/// The COFF and optional headers' fields a loader uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub machine: u16,
    pub time_date_stamp: u32,
    pub characteristics: u16,
    pub image_base: u64,
    pub entry_rva: u32,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub subsystem: u16,
    pub dll_characteristics: u16,
    pub stack_reserve: u64,
    pub stack_commit: u64,
    pub heap_reserve: u64,
    pub heap_commit: u64,
}

/// One section of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

impl Section {
    pub const CODE: u32 = 0x0000_0020;
    pub const INITIALIZED_DATA: u32 = 0x0000_0040;
    pub const UNINITIALIZED_DATA: u32 = 0x0000_0080;
    pub const EXECUTE: u32 = 0x2000_0000;
    pub const READ: u32 = 0x4000_0000;
    pub const WRITE: u32 = 0x8000_0000;

    /// The bytes the section spans once mapped (the larger of its virtual and file sizes).
    pub fn mapped_size(&self) -> u32 {
        self.virtual_size.max(self.raw_size)
    }

    /// Whether `rva` falls inside the section once mapped.
    pub fn contains(&self, rva: u32) -> bool {
        let start = u64::from(self.virtual_address);
        (start..start + u64::from(self.mapped_size())).contains(&u64::from(rva))
    }

    /// `rwx`-style protection, `-` where a right is missing.
    pub fn protection(&self) -> String {
        let has = |flag: u32, c: char| if self.characteristics & flag != 0 { c } else { '-' };
        [
            has(Self::READ, 'r'),
            has(Self::WRITE, 'w'),
            has(Self::EXECUTE, 'x'),
        ]
        .iter()
        .collect()
    }
}

/// A data directory: where a table lies and how long it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Directory {
    pub rva: u32,
    pub size: u32,
}

/// A parsed image over the file's bytes.
#[derive(Debug, Clone)]
pub struct Image<'a> {
    bytes: &'a [u8],
    pub header: Header,
    pub sections: Vec<Section>,
    pub directories: Vec<Directory>,
}

pub(crate) fn read<const N: usize>(
    bytes: &[u8],
    at: usize,
    what: &'static str,
) -> Result<[u8; N], ImageError> {
    let end = at
        .checked_add(N)
        .ok_or(ImageError::Truncated { what, at: usize::MAX })?;
    let slice = bytes
        .get(at..end)
        .ok_or(ImageError::Truncated { what, at: end })?;
    let mut out = [0u8; N];
    out.copy_from_slice(slice);
    Ok(out)
}

pub(crate) fn u16_at(bytes: &[u8], at: usize, what: &'static str) -> Result<u16, ImageError> {
    read::<2>(bytes, at, what).map(u16::from_le_bytes)
}

pub(crate) fn u32_at(bytes: &[u8], at: usize, what: &'static str) -> Result<u32, ImageError> {
    read::<4>(bytes, at, what).map(u32::from_le_bytes)
}

pub(crate) fn u64_at(bytes: &[u8], at: usize, what: &'static str) -> Result<u64, ImageError> {
    read::<8>(bytes, at, what).map(u64::from_le_bytes)
}

impl<'a> Image<'a> {
    /// Reads the headers and the section table.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, ImageError> {
        if u16_at(bytes, 0, "the DOS header")? != 0x5a4d {
            return Err(ImageError::BadSignature {
                what: "the DOS header (MZ)",
            });
        }
        let pe = u32_at(bytes, 0x3c, "the DOS header")? as usize;
        if u32_at(bytes, pe, "the PE signature")? != 0x0000_4550 {
            return Err(ImageError::BadSignature {
                what: "the PE header (PE\\0\\0)",
            });
        }
        let coff = pe + 4;
        let machine = u16_at(bytes, coff, "the COFF header")?;
        if machine != MACHINE_X64 {
            return Err(ImageError::Unsupported {
                what: "machine (x64 expected)",
                value: machine.into(),
            });
        }
        let sections = usize::from(u16_at(bytes, coff + 2, "the COFF header")?);
        let time_date_stamp = u32_at(bytes, coff + 4, "the COFF header")?;
        let optional_size = usize::from(u16_at(bytes, coff + 16, "the COFF header")?);
        let characteristics = u16_at(bytes, coff + 18, "the COFF header")?;

        let opt = coff + 20;
        let magic = u16_at(bytes, opt, "the optional header")?;
        if magic != PE32_PLUS {
            return Err(ImageError::Unsupported {
                what: "optional header (PE32+ expected)",
                value: magic.into(),
            });
        }
        if optional_size < 112 {
            return Err(ImageError::Truncated {
                what: "the optional header",
                at: opt + 112,
            });
        }
        let what = "the optional header";
        let header = Header {
            machine,
            time_date_stamp,
            characteristics,
            entry_rva: u32_at(bytes, opt + 16, what)?,
            image_base: u64_at(bytes, opt + 24, what)?,
            section_alignment: u32_at(bytes, opt + 32, what)?,
            file_alignment: u32_at(bytes, opt + 36, what)?,
            size_of_image: u32_at(bytes, opt + 56, what)?,
            size_of_headers: u32_at(bytes, opt + 60, what)?,
            subsystem: u16_at(bytes, opt + 68, what)?,
            dll_characteristics: u16_at(bytes, opt + 70, what)?,
            stack_reserve: u64_at(bytes, opt + 72, what)?,
            stack_commit: u64_at(bytes, opt + 80, what)?,
            heap_reserve: u64_at(bytes, opt + 88, what)?,
            heap_commit: u64_at(bytes, opt + 96, what)?,
        };
        // At most 16 directories, and no more than the optional header holds.
        let count = (u32_at(bytes, opt + 108, what)? as usize)
            .min(16)
            .min((optional_size - 112) / 8);
        let directories = (0..count)
            .map(|i| {
                let at = opt + 112 + 8 * i;
                Ok(Directory {
                    rva: u32_at(bytes, at, "a data directory")?,
                    size: u32_at(bytes, at + 4, "a data directory")?,
                })
            })
            .collect::<Result<Vec<_>, ImageError>>()?;

        let table = opt + optional_size;
        let sections = (0..sections)
            .map(|i| {
                let at = table + 40 * i;
                let what = "the section table";
                let name = read::<8>(bytes, at, what)?;
                let len = name.iter().position(|&c| c == 0).unwrap_or(8);
                Ok(Section {
                    name: String::from_utf8_lossy(&name[..len]).into_owned(),
                    virtual_size: u32_at(bytes, at + 8, what)?,
                    virtual_address: u32_at(bytes, at + 12, what)?,
                    raw_size: u32_at(bytes, at + 16, what)?,
                    raw_offset: u32_at(bytes, at + 20, what)?,
                    characteristics: u32_at(bytes, at + 36, what)?,
                })
            })
            .collect::<Result<Vec<_>, ImageError>>()?;

        Ok(Image {
            bytes,
            header,
            sections,
            directories,
        })
    }

    /// The file's bytes.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// A data directory, if the image has it (present and not empty).
    pub fn directory(&self, index: usize) -> Option<Directory> {
        self.directories
            .get(index)
            .copied()
            .filter(|d| d.rva != 0 && d.size != 0)
    }

    /// The section `rva` falls in.
    pub fn section_of(&self, rva: u32) -> Option<&Section> {
        self.sections.iter().find(|s| s.contains(rva))
    }

    /// Where in the file the byte at `rva` is, if the file holds it (the headers, or a
    /// section's raw data; a section's zero-filled tail is not in the file).
    pub fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        if rva < self.header.size_of_headers {
            return ((rva as usize) < self.bytes.len()).then_some(rva as usize);
        }
        let s = self.section_of(rva)?;
        let delta = rva - s.virtual_address;
        if delta >= s.raw_size {
            return None;
        }
        let offset = s.raw_offset as usize + delta as usize;
        (offset < self.bytes.len()).then_some(offset)
    }

    /// `len` bytes at `rva`.
    pub fn bytes_at(&self, rva: u32, len: usize, what: &'static str) -> Result<&'a [u8], ImageError> {
        let at = self
            .rva_to_offset(rva)
            .ok_or(ImageError::UnmappedRva { what, rva })?;
        let end = at
            .checked_add(len)
            .ok_or(ImageError::Truncated { what, at: usize::MAX })?;
        self.bytes
            .get(at..end)
            .ok_or(ImageError::Truncated { what, at: end })
    }

    pub(crate) fn u16_rva(&self, rva: u32, what: &'static str) -> Result<u16, ImageError> {
        let at = self
            .rva_to_offset(rva)
            .ok_or(ImageError::UnmappedRva { what, rva })?;
        u16_at(self.bytes, at, what)
    }

    pub(crate) fn u32_rva(&self, rva: u32, what: &'static str) -> Result<u32, ImageError> {
        let at = self
            .rva_to_offset(rva)
            .ok_or(ImageError::UnmappedRva { what, rva })?;
        u32_at(self.bytes, at, what)
    }

    pub(crate) fn u64_rva(&self, rva: u32, what: &'static str) -> Result<u64, ImageError> {
        let at = self
            .rva_to_offset(rva)
            .ok_or(ImageError::UnmappedRva { what, rva })?;
        u64_at(self.bytes, at, what)
    }

    /// The NUL-terminated string at `rva` (at most 4 KiB; bytes that are not UTF-8 are
    /// replaced).
    pub fn str_at(&self, rva: u32, what: &'static str) -> Result<String, ImageError> {
        let at = self
            .rva_to_offset(rva)
            .ok_or(ImageError::UnmappedRva { what, rva })?;
        let tail = &self.bytes[at..];
        let len = tail
            .iter()
            .take(4096)
            .position(|&c| c == 0)
            .ok_or(ImageError::TooLong { what })?;
        Ok(String::from_utf8_lossy(&tail[..len]).into_owned())
    }

    /// The RVA of a virtual address in the image (`None` below the image base or past
    /// 4 GiB from it).
    pub fn va_to_rva(&self, va: u64) -> Option<u32> {
        va.checked_sub(self.header.image_base)
            .and_then(|r| u32::try_from(r).ok())
    }
}
