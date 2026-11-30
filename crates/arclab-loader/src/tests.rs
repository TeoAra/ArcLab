//! Tests of the loader's parts that run without a title: relocations, thunks and TLS.

use std::cell::Cell;

use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, GetLastError, SetLastError};

use crate::bind::{self, Action};
use crate::reloc::apply_table;
use crate::thunk::ThunkPage;
use crate::tls::{TitleTls, next_index, tls_array};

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
fn a_thread_gets_the_title_tls_and_keeps_its_own() {
    std::thread::spawn(|| {
        MINE.with(|m| m.set(41));
        let index = next_index();
        assert!(index >= 1, "the test binary itself has thread-local storage");
        let tls = TitleTls::from_parts(index, vec![1, 2, 3, 4], 12);
        // SAFETY: a fresh thread, nothing else holds its TLS array.
        let block = unsafe { tls.attach() }.unwrap();
        // SAFETY: the array was just installed with `index + 1` entries.
        let entry = unsafe { *tls_array().add(index as usize) };
        assert_eq!(entry, block);
        // SAFETY: the block holds the template followed by its zero fill.
        let bytes = unsafe { std::slice::from_raw_parts(block as *const u8, 16) };
        assert_eq!(&bytes[..4], &[1, 2, 3, 4]);
        assert!(bytes[4..].iter().all(|&b| b == 0));
        // This thread's own thread-locals still work through the new array.
        assert_eq!(MINE.with(Cell::get), 41);
        crate::tls::restore();
        // SAFETY: reads the thread environment block.
        assert_ne!(unsafe { tls_array() } as usize, 0);
    })
    .join()
    .unwrap();
}
