//! Tests of the loader's parts that run without a title: relocations, thunks and TLS.

use std::cell::Cell;

use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, GetLastError, SetLastError};

use crate::bind::{self, Action};
use crate::reloc::apply_table;
use crate::thunk::ThunkPage;
use crate::tls::tls_array;

fn block(page: u32, entries: &[u16]) -> Vec<u8> {
    let size = 8 + 2 * entries.len() as u32;
    let mut b = page.to_le_bytes().to_vec();
    b.extend(size.to_le_bytes());
    for e in entries {
        b.extend(e.to_le_bytes());
    }
    b
}

#[test]
fn relocations_add_the_delta_to_each_address() {
    let mut mapped = vec![0u8; 0x3000];
    mapped[0x1008..0x1010].copy_from_slice(&0x1_4000_2000u64.to_le_bytes());
    mapped[0x2010..0x2014].copy_from_slice(&0x4000_1000u32.to_le_bytes());
    let mut table = block(0x1000, &[(10 << 12) | 0x008, 0]);
    table.extend(block(0x2000, &[(3 << 12) | 0x010, 0]));
    let applied = apply_table(&table, &mut mapped, 0x10_0000).unwrap();
    assert_eq!(applied, 2);
    assert_eq!(
        u64::from_le_bytes(mapped[0x1008..0x1010].try_into().unwrap()),
        0x1_4010_2000
    );
    assert_eq!(
        u32::from_le_bytes(mapped[0x2010..0x2014].try_into().unwrap()),
        0x4010_1000
    );
}

#[test]
fn relocations_refuse_unknown_kinds_and_addresses_outside() {
    let mut mapped = vec![0u8; 0x1000];
    assert!(apply_table(&block(0, &[(5 << 12) | 8]), &mut mapped, 1).is_err());
    assert!(apply_table(&block(0xff8, &[(10 << 12) | 4]), &mut mapped, 1).is_err());
    // A block size smaller than its header.
    let mut bad = block(0, &[]);
    bad[4] = 4;
    assert!(apply_table(&bad, &mut mapped, 1).is_err());
}

extern "system" fn add6(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> u64 {
    a.wrapping_add(b.wrapping_mul(2))
        .wrapping_add(c.wrapping_mul(3))
        .wrapping_add(d.wrapping_mul(4))
        .wrapping_add(e.wrapping_mul(5))
        .wrapping_add(f.wrapping_mul(6))
}

extern "system" fn mix(a: f64, b: f32, c: f64, d: f64) -> f64 {
    a * 2.0 + f64::from(b) - c / d
}

#[test]
fn a_forwarded_call_keeps_every_argument() {
    let ints = bind::register("test.dll", "add6", Action::Forward(add6 as *const () as usize));
    let floats = bind::register("test.dll", "mix", Action::Forward(mix as *const () as usize));
    let page = ThunkPage::new(&[ints, floats]).unwrap();
    // SAFETY: the thunks forward to functions of exactly these signatures.
    let f: extern "system" fn(u64, u64, u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(page.address(0)) };
    let g: extern "system" fn(f64, f32, f64, f64) -> f64 = unsafe { std::mem::transmute(page.address(1)) };
    assert_eq!(f(1, 2, 3, 4, 5, 6), add6(1, 2, 3, 4, 5, 6));
    assert_eq!(f(u64::MAX, 0, 7, 0, 0, 9), add6(u64::MAX, 0, 7, 0, 0, 9));
    assert_eq!(g(1.5, 0.25, 9.0, 3.0), mix(1.5, 0.25, 9.0, 3.0));
    let b = bind::binding(ints).unwrap();
    assert_eq!(b.calls(), 2);
    let first = bind::first_calls().into_iter().find(|r| r.index == ints).unwrap();
    assert_eq!(first.args, [1, 2, 3, 4]);
}

#[test]
fn a_missing_call_returns_its_value_and_sets_the_last_error() {
    let index = bind::register("test.dll", "missing", Action::Missing(0x8000_4001));
    let page = ThunkPage::new(&[index]).unwrap();
    // SAFETY: a missing binding returns a value whatever the arguments.
    let f: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(page.address(0)) };
    // SAFETY: the thread's last error.
    unsafe { SetLastError(0) };
    assert_eq!(f(10, 20), 0x8000_4001);
    assert_eq!(unsafe { GetLastError() }, ERROR_CALL_NOT_IMPLEMENTED);
}

thread_local! {
    static MINE: Cell<u32> = const { Cell::new(7) };
}

#[test]
fn the_tls_module_reads_back_as_a_dll_with_the_template() {
    let dll = crate::tls_dll::build(&[1, 2, 3, 4], 12, 0x0050_0000);
    let image = arclab_image::Image::parse(&dll).unwrap();
    assert_eq!(image.header.characteristics & 0x2000, 0x2000, "a DLL");
    assert_eq!(
        image.section_of(image.header.entry_rva).map(|s| s.name.as_str()),
        Some(".text")
    );
    assert!(
        image.directory(arclab_image::dir::IMPORT).is_some(),
        "an (empty) import table"
    );
    assert!(image.imports().unwrap().is_empty());
    let tls = image.tls().unwrap().unwrap();
    // The zero fill is written out in the template.
    assert_eq!(tls.raw_data_end - tls.raw_data_start, 16);
    assert_eq!(tls.zero_fill, 0);
    assert_eq!(tls.characteristics, 0x0050_0000);
    assert!(tls.callbacks.is_empty());
    let relocations = image.relocations().unwrap();
    assert_eq!(relocations.by_kind[10], 4, "the directory's four addresses");
}

#[test]
fn every_thread_gets_the_title_template_and_keeps_its_own() {
    let dir = std::env::temp_dir().join("arclab-tls-test");
    let index = crate::tls_dll::load(&dir, &[1, 2, 3, 4], 12, 0).unwrap();
    assert!(index >= 1, "the test binary itself has thread-local storage at 0");
    let read = move || {
        // SAFETY: Windows gave every thread an entry `index`, a copy of the template and
        // its zero fill.
        unsafe {
            let block = *tls_array().add(index as usize);
            std::slice::from_raw_parts(block as *const u8, 16).to_vec()
        }
    };
    // A thread that existed before the load, and one started after it.
    let here = read();
    let there = std::thread::spawn(move || {
        MINE.with(|m| m.set(41));
        let bytes = read();
        // This thread's own thread-locals are untouched.
        assert_eq!(MINE.with(Cell::get), 41);
        bytes
    })
    .join()
    .unwrap();
    for bytes in [here, there] {
        assert_eq!(&bytes[..4], &[1, 2, 3, 4]);
        assert!(bytes[4..].iter().all(|&b| b == 0));
    }
}

#[test]
fn tls_loads_are_recognised_and_rewritten() {
    use crate::tls::{load_at, load_bytes, rewrite};
    assert_eq!(load_bytes(0), [0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0, 0, 0]);
    assert_eq!(load_bytes(9), [0x65, 0x4c, 0x8b, 0x0c, 0x25, 0x58, 0, 0, 0]);
    let mut code = vec![0x90];
    code.extend(load_bytes(0));
    code.extend([0x48, 0x8b, 0x00]); // mov rax, [rax]
    code.extend(load_bytes(9));
    assert_eq!(load_at(&code, 1), Some(0));
    assert_eq!(load_at(&code, 13), Some(9));
    assert_eq!(load_at(&code, 0), None);
    let start = 0x1_4000_1000usize;
    let thunks = 0x1_3fff_0000usize;
    assert_eq!(rewrite(&mut code, start, thunks), Some(2));
    assert_eq!(code[1], 0xe8);
    let rel = i32::from_le_bytes(code[2..6].try_into().unwrap());
    assert_eq!((start + 1 + 5) as i64 + i64::from(rel), thunks as i64);
    assert_eq!(&code[6..10], &[0x0f, 0x1f, 0x40, 0x00]);
    assert_eq!(&code[10..13], &[0x48, 0x8b, 0x00]);
    let rel9 = i32::from_le_bytes(code[14..18].try_into().unwrap());
    assert_eq!(
        (start + 13 + 5) as i64 + i64::from(rel9),
        (thunks + 9 * 32) as i64
    );
    // A thunk beyond a 32-bit call's reach is refused.
    let mut far = load_bytes(1).to_vec();
    assert_eq!(rewrite(&mut far, 0x7000_0000_0000, 0x1000), None);
}

#[test]
fn tls_thunks_encode_lea_for_each_register() {
    use crate::tls::thunk_bytes;
    assert_eq!(
        &thunk_bytes(0, 0x18)[9..],
        &[0x48, 0x8d, 0x80, 0x18, 0, 0, 0, 0xc3]
    );
    assert_eq!(
        &thunk_bytes(9, 0x18)[9..],
        &[0x4d, 0x8d, 0x89, 0x18, 0, 0, 0, 0xc3]
    );
    assert_eq!(
        &thunk_bytes(12, 0x18)[9..],
        &[0x4d, 0x8d, 0xa4, 0x24, 0x18, 0, 0, 0, 0xc3]
    );
    assert_eq!(&thunk_bytes(5, 8)[9..], &[0x48, 0x8d, 0xad, 0x08, 0, 0, 0, 0xc3]);
}

#[test]
fn the_rax_tls_thunk_yields_the_entry_address() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
    };
    let code = crate::tls::thunk_bytes(0, 3 * 8);
    // SAFETY: a fresh page, written then made executable, holding a leaf function.
    unsafe {
        let page = VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert!(!page.is_null());
        std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
        let mut old = 0;
        assert_ne!(VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut old), 0);
        let f: extern "system" fn() -> usize = std::mem::transmute(page);
        assert_eq!(f(), tls_array() as usize + 24);
    }
}
