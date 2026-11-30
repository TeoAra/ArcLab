//! A small DLL that carries the title's TLS template, so that Windows keeps the title's
//! thread-local storage like any module's.
//!
//! Replacing a thread's TLS array by hand broke when Windows rebuilt the arrays (it keeps
//! them in its own format and frees them its own way): the process heap was corrupted and
//! the array pointer left dangling, 0.13 s into the title's start-up. Instead ArcLab writes
//! a DLL whose only content is a TLS directory with the title's template, and loads it:
//! Windows gives it an index and every thread, present and future, its own copy of the
//! template, and keeps them through any later module load. The title's loads of the TLS
//! array are redirected to that index (`tls::redirect_loads`).

use std::path::{Path, PathBuf};

use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

use crate::LoadError;

const BASE: u64 = 0x1_8000_0000;
const FILE_ALIGN: u32 = 0x200;
const SECTION_ALIGN: u32 = 0x1000;
const HEADERS: u32 = 0x400;
/// Layout of the `.tls` section (RVA 0x1000): the directory, the index, the (empty)
/// callback list, then the template.
const TLS_RVA: u32 = 0x1000;
const INDEX_RVA: u32 = TLS_RVA + 0x30;
const CALLBACKS_RVA: u32 = TLS_RVA + 0x38;
const TEMPLATE_RVA: u32 = TLS_RVA + 0x40;

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// The DLL's bytes: headers, a `.tls` section holding a TLS directory over `template`
/// (with `zero_fill` bytes of zeros after it and the template's alignment in
/// `characteristics`), and a `.reloc` section for the directory's four addresses.
pub fn build(template: &[u8], zero_fill: u32, characteristics: u32) -> Vec<u8> {
    // Windows ignores a TLS directory's zero fill (compilers write those zeros into the
    // template): the bytes after the template were heap leftovers in this crate's test. So
    // the zeros go into the template, and the directory's zero fill is 0.
    let mut full = template.to_vec();
    full.resize(template.len() + zero_fill as usize, 0);
    let template = full.as_slice();
    let tls_size = TEMPLATE_RVA - TLS_RVA + template.len() as u32;
    let tls_raw = tls_size.next_multiple_of(FILE_ALIGN);
    // A `DllMain` that only returns TRUE: without an entry point Windows loaded the DLL but
    // gave its TLS no index (seen on Windows 11 26200).
    let text_rva = TLS_RVA + tls_size.next_multiple_of(SECTION_ALIGN);
    let reloc_rva = text_rva + SECTION_ALIGN;
    let reloc_size = 16u32;
    let image_size = reloc_rva + SECTION_ALIGN;
    let tls_file = HEADERS;
    let text_file = tls_file + tls_raw;
    let reloc_file = text_file + FILE_ALIGN;
    let mut b = vec![0u8; (reloc_file + FILE_ALIGN) as usize];

    put16(&mut b, 0, 0x5a4d);
    put32(&mut b, 0x3c, 0x80);
    put32(&mut b, 0x80, 0x0000_4550);
    let coff = 0x84;
    put16(&mut b, coff, 0x8664);
    put16(&mut b, coff + 2, 3); // sections
    put16(&mut b, coff + 16, 240); // optional header size
    put16(&mut b, coff + 18, 0x2022); // executable image, large address aware, DLL
    let opt = coff + 20;
    put16(&mut b, opt, 0x20b);
    put32(&mut b, opt + 16, text_rva); // the entry point: `mov eax, 1; ret`
    put64(&mut b, opt + 24, BASE);
    put32(&mut b, opt + 32, SECTION_ALIGN);
    put32(&mut b, opt + 36, FILE_ALIGN);
    put16(&mut b, opt + 40, 6); // operating system version 6.0
    put16(&mut b, opt + 48, 6); // subsystem version 6.0
    put32(&mut b, opt + 56, image_size);
    put32(&mut b, opt + 60, HEADERS);
    put16(&mut b, opt + 68, 2); // Windows GUI
    put16(&mut b, opt + 70, 0x0160); // high-entropy VA, relocatable, NX compatible
    put64(&mut b, opt + 72, 0x10_0000);
    put64(&mut b, opt + 80, 0x1000);
    put64(&mut b, opt + 88, 0x10_0000);
    put64(&mut b, opt + 96, 0x1000);
    put32(&mut b, opt + 108, 16);
    let dirs = opt + 112;
    put32(&mut b, dirs + 8, text_rva + 0x10); // import table: its terminator alone
    put32(&mut b, dirs + 8 + 4, 20);
    put32(&mut b, dirs + 8 * 5, reloc_rva); // base relocations
    put32(&mut b, dirs + 8 * 5 + 4, reloc_size);
    put32(&mut b, dirs + 8 * 9, TLS_RVA); // thread-local storage
    put32(&mut b, dirs + 8 * 9 + 4, 40);

    let table = opt + 240;
    let section =
        |b: &mut Vec<u8>, i: usize, name: &[u8], rva: u32, size: u32, raw: u32, file: u32, flags: u32| {
            let at = table + 40 * i;
            b[at..at + name.len()].copy_from_slice(name);
            put32(b, at + 8, size);
            put32(b, at + 12, rva);
            put32(b, at + 16, raw);
            put32(b, at + 20, file);
            put32(b, at + 36, flags);
        };
    section(
        &mut b,
        0,
        b".tls",
        TLS_RVA,
        tls_size,
        tls_raw,
        tls_file,
        0xc000_0040,
    ); // data, read, write
    section(
        &mut b,
        1,
        b".text",
        text_rva,
        6,
        FILE_ALIGN,
        text_file,
        0x6000_0020,
    ); // code, execute, read
    b[text_file as usize..text_file as usize + 6].copy_from_slice(&[0xb8, 1, 0, 0, 0, 0xc3]);
    section(
        &mut b,
        2,
        b".reloc",
        reloc_rva,
        reloc_size,
        FILE_ALIGN,
        reloc_file,
        0x4200_0040,
    ); // data, read, discardable

    let t = tls_file as usize;
    put64(&mut b, t, BASE + u64::from(TEMPLATE_RVA));
    put64(
        &mut b,
        t + 8,
        BASE + u64::from(TEMPLATE_RVA) + template.len() as u64,
    );
    put64(&mut b, t + 16, BASE + u64::from(INDEX_RVA));
    put64(&mut b, t + 24, BASE + u64::from(CALLBACKS_RVA));
    put32(&mut b, t + 32, 0); // zero fill: written out above
    put32(&mut b, t + 36, characteristics);
    let template_at = t + (TEMPLATE_RVA - TLS_RVA) as usize;
    b[template_at..template_at + template.len()].copy_from_slice(template);

    let r = reloc_file as usize;
    put32(&mut b, r, TLS_RVA);
    put32(&mut b, r + 4, reloc_size);
    for (k, offset) in [0u16, 8, 16, 24].into_iter().enumerate() {
        put16(&mut b, r + 8 + 2 * k, (10 << 12) | offset); // DIR64
    }
    b
}

/// Writes the DLL into `dir` (one file per module of the title's and per process, so that two
/// modules or two runs never share one: a second load of the same file would give the same
/// TLS index) and loads it. Returns the TLS index Windows gave it.
pub fn load(dir: &Path, template: &[u8], zero_fill: u32, characteristics: u32) -> Result<u32, LoadError> {
    static MADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::fs::create_dir_all(dir).map_err(|_| LoadError::Layout("cannot create the TLS module's folder"))?;
    // Files of earlier runs that are no longer loaded are removed (a loaded one refuses), once.
    if n == 0
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("title-tls-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let path: PathBuf = dir.join(format!("title-tls-{}-{n}.dll", std::process::id()));
    std::fs::write(&path, build(template, zero_fill, characteristics))
        .map_err(|_| LoadError::Layout("cannot write the TLS module"))?;
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: a NUL-terminated path to the module just written; it has no entry point.
    let module = unsafe { LoadLibraryW(wide.as_ptr()) } as usize;
    if module == 0 {
        return Err(crate::system("load the TLS module"));
    }
    // SAFETY: the module's index slot, which Windows filled when it loaded the module.
    Ok(unsafe { std::ptr::read_volatile((module + INDEX_RVA as usize) as *const u32) })
}
