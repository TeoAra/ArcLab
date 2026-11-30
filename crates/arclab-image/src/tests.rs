//! Tests on a small image built here byte by byte, laid out as the specification says.

use crate::tables::{Import, Relocations};
use crate::{Image, ImageError, MACHINE_X64, dir};

const FILE_ALIGN: usize = 0x200;
const TEXT_RAW: usize = 0x400;
const RDATA_RAW: usize = 0x600;
const RDATA_RVA: u32 = 0x2000;

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn put_str(b: &mut [u8], at: usize, s: &str) {
    b[at..at + s.len()].copy_from_slice(s.as_bytes());
    b[at + s.len()] = 0;
}
/// The file offset of an RVA in `.rdata`.
fn rd(rva: u32) -> usize {
    RDATA_RAW + (rva - RDATA_RVA) as usize
}

/// Two sections (`.text` code, `.rdata` with an import table, an export table, a TLS
/// directory and one relocation block), image base 0x1_4000_0000.
fn sample() -> Vec<u8> {
    let mut b = vec![0u8; RDATA_RAW + 2 * FILE_ALIGN];
    put16(&mut b, 0, 0x5a4d);
    put32(&mut b, 0x3c, 0x80);
    put32(&mut b, 0x80, 0x0000_4550);
    let coff = 0x84;
    put16(&mut b, coff, MACHINE_X64);
    put16(&mut b, coff + 2, 2);
    put32(&mut b, coff + 4, 0x5f00_0000);
    put16(&mut b, coff + 16, 240);
    put16(&mut b, coff + 18, 0x22);
    let opt = coff + 20;
    put16(&mut b, opt, 0x20b);
    put32(&mut b, opt + 16, 0x1010);
    put64(&mut b, opt + 24, 0x1_4000_0000);
    put32(&mut b, opt + 32, 0x1000);
    put32(&mut b, opt + 36, FILE_ALIGN as u32);
    put32(&mut b, opt + 56, 0x3000);
    put32(&mut b, opt + 60, 0x400);
    put16(&mut b, opt + 68, 2);
    put16(&mut b, opt + 70, 0x8160);
    put64(&mut b, opt + 72, 0x10_0000);
    put64(&mut b, opt + 80, 0x1000);
    put32(&mut b, opt + 108, 16);
    let dirs = opt + 112;
    let set_dir = |b: &mut Vec<u8>, index: usize, rva: u32, size: u32| {
        put32(b, dirs + 8 * index, rva);
        put32(b, dirs + 8 * index + 4, size);
    };
    set_dir(&mut b, dir::IMPORT, 0x2000, 40);
    set_dir(&mut b, dir::EXPORT, 0x2200, 0x100);
    set_dir(&mut b, dir::TLS, 0x2300, 40);
    set_dir(&mut b, dir::BASE_RELOCATION, 0x2380, 12);

    let table = opt + 240;
    let section = |b: &mut Vec<u8>, i: usize, name: &str, va: u32, vsize: u32, raw: usize, flags: u32| {
        let at = table + 40 * i;
        b[at..at + name.len()].copy_from_slice(name.as_bytes());
        put32(b, at + 8, vsize);
        put32(b, at + 12, va);
        put32(b, at + 16, vsize.next_multiple_of(FILE_ALIGN as u32));
        put32(b, at + 20, raw as u32);
        put32(b, at + 36, flags);
    };
    section(&mut b, 0, ".text", 0x1000, 0x100, TEXT_RAW, 0x6000_0020);
    section(&mut b, 1, ".rdata", RDATA_RVA, 0x400, RDATA_RAW, 0x4000_0040);

    // Imports: one descriptor, then the zero one.
    put32(&mut b, rd(0x2000), 0x2040);
    put32(&mut b, rd(0x2000) + 12, 0x2080);
    put32(&mut b, rd(0x2000) + 16, 0x2060);
    for table in [0x2040, 0x2060] {
        put64(&mut b, rd(table), 0x20a0);
        put64(&mut b, rd(table) + 8, (1 << 63) | 7);
    }
    put_str(&mut b, rd(0x2080), "kernelx.dll");
    put16(&mut b, rd(0x20a0), 3);
    put_str(&mut b, rd(0x20a2), "XMemAlloc");

    // Exports: two functions, the second a forwarder; one name.
    let e = rd(0x2200);
    put32(&mut b, e + 12, 0x2280);
    put32(&mut b, e + 16, 1);
    put32(&mut b, e + 20, 2);
    put32(&mut b, e + 24, 1);
    put32(&mut b, e + 28, 0x2240);
    put32(&mut b, e + 32, 0x2250);
    put32(&mut b, e + 36, 0x2260);
    put32(&mut b, rd(0x2240), 0x1010);
    put32(&mut b, rd(0x2244), 0x2290);
    put32(&mut b, rd(0x2250), 0x2270);
    put16(&mut b, rd(0x2260), 0);
    put_str(&mut b, rd(0x2270), "Start");
    put_str(&mut b, rd(0x2280), "title.exe");
    put_str(&mut b, rd(0x2290), "other.Func");

    // TLS: two callbacks at 0x2340 (as virtual addresses).
    let t = rd(0x2300);
    put64(&mut b, t, 0x1_4000_2400);
    put64(&mut b, t + 8, 0x1_4000_2410);
    put64(&mut b, t + 16, 0x1_4000_2420);
    put64(&mut b, t + 24, 0x1_4000_2340);
    put64(&mut b, rd(0x2340), 0x1_4000_1020);
    put64(&mut b, rd(0x2348), 0x1_4000_1030);

    // Relocations: one block for page 0x1000, a DIR64 entry and a padding entry.
    put32(&mut b, rd(0x2380), 0x1000);
    put32(&mut b, rd(0x2380) + 4, 12);
    put16(&mut b, rd(0x2380) + 8, (10 << 12) | 0x008);
    put16(&mut b, rd(0x2380) + 10, 0);
    b
}

#[test]
fn reads_the_headers_and_sections() {
    let b = sample();
    let image = Image::parse(&b).unwrap();
    assert_eq!(image.header.machine, MACHINE_X64);
    assert_eq!(image.header.entry_rva, 0x1010);
    assert_eq!(image.header.image_base, 0x1_4000_0000);
    assert_eq!(image.header.size_of_image, 0x3000);
    assert_eq!(image.header.subsystem, 2);
    assert_eq!(image.directories.len(), 16);
    assert_eq!(image.sections.len(), 2);
    assert_eq!(image.sections[0].name, ".text");
    assert_eq!(image.sections[0].protection(), "r-x");
    assert_eq!(image.sections[1].protection(), "r--");
    assert_eq!(image.section_of(0x1010).map(|s| s.name.as_str()), Some(".text"));
}

#[test]
fn maps_rvas_to_the_file() {
    let b = sample();
    let image = Image::parse(&b).unwrap();
    assert_eq!(image.rva_to_offset(0x40), Some(0x40));
    assert_eq!(image.rva_to_offset(0x1010), Some(TEXT_RAW + 0x10));
    assert_eq!(image.rva_to_offset(0x2080), Some(rd(0x2080)));
    // Past both sections, and in a gap between them.
    assert_eq!(image.rva_to_offset(0x9000), None);
    assert_eq!(image.rva_to_offset(0x1800), None);
    assert_eq!(image.va_to_rva(0x1_4000_1010), Some(0x1010));
    assert_eq!(image.va_to_rva(0x1000), None);
}

#[test]
fn reads_imports_by_name_and_by_ordinal() {
    let b = sample();
    let image = Image::parse(&b).unwrap();
    let imports = image.imports().unwrap();
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].name, "kernelx.dll");
    assert_eq!(imports[0].address_table_rva, 0x2060);
    assert_eq!(
        imports[0].functions,
        vec![
            Import::Name {
                hint: 3,
                name: "XMemAlloc".into()
            },
            Import::Ordinal(7)
        ]
    );
    assert_eq!(imports[0].functions[1].label(), "#7");
    assert!(image.delay_imports().unwrap().is_empty());
}

#[test]
fn reads_exports_and_forwarders() {
    let b = sample();
    let image = Image::parse(&b).unwrap();
    let exports = image.exports().unwrap().unwrap();
    assert_eq!(exports.name, "title.exe");
    assert_eq!(exports.entries.len(), 2);
    assert_eq!(exports.entries[0].ordinal, 1);
    assert_eq!(exports.entries[0].name.as_deref(), Some("Start"));
    assert_eq!(exports.entries[0].rva, 0x1010);
    assert_eq!(exports.entries[1].forward.as_deref(), Some("other.Func"));
    assert_eq!(exports.entries[1].rva, 0);
}

#[test]
fn reads_tls_callbacks() {
    let b = sample();
    let image = Image::parse(&b).unwrap();
    let tls = image.tls().unwrap().unwrap();
    assert_eq!(tls.raw_data_start, 0x1_4000_2400);
    assert_eq!(tls.index_address, 0x1_4000_2420);
    assert_eq!(tls.callbacks, vec![0x1_4000_1020, 0x1_4000_1030]);
}

#[test]
fn counts_relocations_by_kind() {
    let b = sample();
    let image = Image::parse(&b).unwrap();
    let mut expected = Relocations {
        blocks: 1,
        entries: 2,
        ..Default::default()
    };
    expected.by_kind[10] = 1;
    expected.by_kind[0] = 1;
    assert_eq!(image.relocations().unwrap(), expected);
}

#[test]
fn refuses_what_is_not_an_x64_image() {
    let mut b = sample();
    assert!(matches!(
        Image::parse(&b[..0x100]),
        Err(ImageError::Truncated { .. })
    ));
    b[0] = b'X';
    assert!(matches!(Image::parse(&b), Err(ImageError::BadSignature { .. })));
    let mut b = sample();
    put16(&mut b, 0x84, 0x14c);
    assert!(matches!(Image::parse(&b), Err(ImageError::Unsupported { .. })));
}

/// Every cut of the file and every damaged byte gives an answer, never a panic.
#[test]
fn never_panics_on_damaged_files() {
    let b = sample();
    for len in 0..b.len() {
        if let Ok(image) = Image::parse(&b[..len]) {
            let _ = (
                image.imports(),
                image.delay_imports(),
                image.exports(),
                image.tls(),
                image.relocations(),
            );
        }
    }
    for at in (0..0x400).chain(RDATA_RAW..RDATA_RAW + 0x400) {
        for value in [0x00, 0x7f, 0xff] {
            let mut damaged = b.clone();
            damaged[at] = value;
            if let Ok(image) = Image::parse(&damaged) {
                let _ = (
                    image.imports(),
                    image.delay_imports(),
                    image.exports(),
                    image.tls(),
                    image.relocations(),
                );
            }
        }
    }
}
