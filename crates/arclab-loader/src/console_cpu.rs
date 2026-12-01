//! Instructions of the console's processor that a PC's may not have.
//!
//! The console's processor is an AMD Zen 2, and the title uses AMD-only instructions:
//! `clzero` (zero the 64-byte cache line at `rax`), with which it zeroes memory in loops all
//! through a frame, and `monitorx`/`mwaitx` (wait for a store to a line) in its waits. An
//! Intel processor raises an illegal instruction exception on them. ArcLab takes the
//! exception where the title's code raised it and rewrites that code so that it does not
//! raise it again: one exception per place, not one per cache line (the VIctory projects
//! measured about 25,000 exceptions a second when every `clzero` was done in the handler).
//!
//! - A `clzero` loop of the title's shape, `clzero; add rax, 64; cmp rax, reg; jb loop` (12
//!   bytes; at title+0x4e8aa70 the register is `r10`), becomes a jump to the same loop written
//!   with plain stores, in code of ArcLab's near the title's. Every register and the flags
//!   leave it as they leave the title's loop.
//! - `monitorx` and `mwaitx` become a 3-byte no-op: the title's wait loops look at their
//!   value again after the wait.
//! - A `clzero` of any other shape is done in the handler, each time.
//!
//! Code is rewritten only at the faulting address, where an instruction is known to start,
//! and with aligned atomic stores, so that another thread fetching it sees the old bytes
//! (which raise the exception again, and the handler finds the new ones) or the new ones,
//! never a mix. The opcodes are AMD's: `clzero` 0f 01 fc, `monitorx` 0f 01 fa, `mwaitx`
//! 0f 01 fb.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const CLZERO: [u8; 3] = [0x0f, 0x01, 0xfc];
const MONITORX: [u8; 3] = [0x0f, 0x01, 0xfa];
const MWAITX: [u8; 3] = [0x0f, 0x01, 0xfb];
/// A 3-byte no-op (`nop dword [rax]`).
const NOP3: [u8; 3] = [0x0f, 0x1f, 0x00];

/// `clzero` loops rewritten, waits rewritten, and `clzero`s done in the handler.
pub static LOOPS: AtomicU64 = AtomicU64::new(0);
pub static WAITS: AtomicU64 = AtomicU64::new(0);
pub static DONE_HERE: AtomicU64 = AtomicU64::new(0);

/// Whether `len` bytes at `at` are in one of the title's images: only its code is rewritten.
fn in_title(at: usize, len: usize) -> bool {
    crate::run::title_image_of(at).is_some_and(|(_, end)| at + len <= end)
}

/// One rewrite at a time; and the room for loops near the title's code: where, and how much
/// is used.
static REWRITE: Mutex<Option<(usize, usize)>> = Mutex::new(None);
const ROOM: usize = 64 << 10;

/// The register a loop compares `rax` with, from its `cmp rax, reg` (REX.W, 0x39, a
/// register-to-register ModRM with `rax` as r/m): its number, not `rax`.
fn compared(cmp: [u8; 3]) -> Option<u8> {
    let [rex, op, modrm] = cmp;
    if !matches!(rex, 0x48 | 0x4c) || op != 0x39 || modrm & 0xc7 != 0xc0 {
        return None;
    }
    let reg = (modrm >> 3 & 7) | if rex == 0x4c { 8 } else { 0 };
    (reg != 0).then_some(reg)
}

/// The register a loop's `cmp` names, if `code` (12 bytes at a `clzero`) is the title's
/// loop: `clzero; add rax, 64; cmp rax, reg; jb loop`.
fn loop_shape(code: &[u8; 12]) -> Option<[u8; 3]> {
    let add_rax_64 = [0x48, 0x83, 0xc0, 0x40];
    (code[..3] == CLZERO && code[3..7] == add_rax_64 && code[10..] == [0x72, 0xf4])
        .then(|| [code[7], code[8], code[9]])
        .filter(|&cmp| compared(cmp).is_some())
}

/// The loop with plain stores, as code to put at `at`, ending with `end`'s bytes (a jump
/// back after the title's loop, or a return in tests): a scratch register that is not the
/// compared one is kept on the stack around the loop.
fn loop_code(cmp: [u8; 3], end: &[u8]) -> Option<Vec<u8>> {
    let reg = compared(cmp)?;
    // rcx, or rdx when the loop compares with rcx.
    let scratch: u8 = if reg == 1 { 2 } else { 1 };
    let mut c = vec![0x50 + scratch]; // push scratch
    let start = c.len();
    c.extend([0x48, 0x89, 0xc0 | scratch]); // mov scratch, rax
    c.extend([0x48, 0x83, 0xe0 | scratch, 0xc0]); // and scratch, -64
    c.extend([0x48, 0xc7, scratch, 0, 0, 0, 0]); // mov qword [scratch], 0
    for k in 1..8u8 {
        c.extend([0x48, 0xc7, 0x40 | scratch, k * 8, 0, 0, 0, 0]); // mov qword [scratch + 8k], 0
    }
    c.extend([0x48, 0x83, 0xc0, 0x40]); // add rax, 64
    c.extend(cmp);
    let back = i8::try_from(start as i64 - (c.len() as i64 + 2)).ok()?;
    c.extend([0x72, back as u8]); // jb start
    c.push(0x58 + scratch); // pop scratch (the flags stay the compare's)
    c.extend(end);
    Some(c)
}

/// `jmp rel32` from `at` to `to`, if it reaches.
fn jump(at: usize, to: usize) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe9, a, b, c, d])
}

/// Room for code within a `jmp rel32` of `at`: committed, executable memory of ArcLab's.
fn room_near(at: usize) -> Option<usize> {
    let at = at & !0xffff;
    (1..0x7000usize)
        .flat_map(|k| [at.checked_add(k << 16), at.checked_sub(k << 16)])
        .flatten()
        .find_map(|place| {
            // SAFETY: takes free memory at that address, or fails.
            let got = unsafe {
                VirtualAlloc(
                    place as *const _,
                    ROOM,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            } as usize;
            (got != 0).then_some(got)
        })
}

/// Writes `bytes` at `at` in the title's code with one aligned atomic store of the 8 bytes
/// that hold them; false if they do not fit in one.
///
/// # Safety
/// `at` is code of the title's image that no thread executes past its first byte meanwhile.
unsafe fn store_atomic(at: usize, bytes: &[u8]) -> bool {
    let word = at & !7;
    if at + bytes.len() > word + 8 {
        return false;
    }
    let mut old = 0;
    // SAFETY: the page of the title's code that holds the bytes.
    if unsafe { VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    // SAFETY: an aligned word of the title's code, now writable.
    let cell = unsafe { &*(word as *const AtomicU64) };
    let mut current = cell.load(Ordering::Acquire);
    loop {
        let mut b = current.to_le_bytes();
        b[at - word..at - word + bytes.len()].copy_from_slice(bytes);
        match cell.compare_exchange(
            current,
            u64::from_le_bytes(b),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(now) => current = now,
        }
    }
    let mut back = 0;
    // SAFETY: as above; the protection it had (code: execute and read).
    unsafe {
        VirtualProtect(
            word as *const _,
            8,
            if old == 0 { PAGE_EXECUTE_READ } else { old },
            &mut back,
        );
        FlushInstructionCache(GetCurrentProcess(), word as *const _, 8);
    }
    true
}

/// Plain stores at `at` in the title's code (bytes no thread executes).
///
/// # Safety
/// As [`store_atomic`], for bytes no thread executes at all.
unsafe fn store(at: usize, bytes: &[u8]) -> bool {
    let mut old = 0;
    // SAFETY: the title's code pages that hold the bytes.
    if unsafe { VirtualProtect(at as *const _, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    // SAFETY: writable now; nobody runs these bytes.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
    let mut back = 0;
    // SAFETY: as above.
    unsafe {
        VirtualProtect(at as *const _, bytes.len(), old, &mut back);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
    }
    true
}

/// Rewrites the title's `clzero` loop at `at` (its compare `cmp`) as a jump to the loop with
/// plain stores; the address of that code, where the faulting thread goes on.
///
/// No thread is ever past the loop's `clzero` (on this processor it always faults first),
/// so the bytes after it can take the long jump, and a short jump to it takes the place of
/// the `clzero`'s first two bytes, atomically.
///
/// # Safety
/// `at` is a `clzero` loop in the title's code, 12 bytes.
unsafe fn rewrite_loop(at: usize, cmp: [u8; 3]) -> Option<usize> {
    let mut room = REWRITE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the title's code, readable.
    if unsafe { std::ptr::read(at as *const [u8; 3]) } != CLZERO {
        // Another thread rewrote it meanwhile: going on at `at` takes the new jump.
        return Some(at);
    }
    // The short jump must go in with one aligned store: nothing is written otherwise, and
    // the loop's `clzero`s are done in the handler.
    if at & 7 == 7 {
        return None;
    }
    if room.is_none() {
        *room = room_near(at).map(|place| (place, 0));
    }
    let (place, used) = room.as_mut()?;
    let stub = *place + *used;
    let mut code = loop_code(cmp, &[0; 5])?;
    let back = jump(stub + code.len() - 5, at + 12)?;
    let n = code.len();
    code[n - 5..].copy_from_slice(&back);
    if *used + code.len() > ROOM {
        return None;
    }
    let long = jump(at + 5, stub)?;
    // SAFETY: ArcLab's room, writable and executable; then the title's loop, whose bytes
    // after the `clzero` no thread runs.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        FlushInstructionCache(GetCurrentProcess(), stub as *const _, code.len());
        if !store(at + 5, &long) || !store_atomic(at, &[0xeb, 0x03]) {
            return None;
        }
    }
    *used += code.len().next_multiple_of(16);
    LOOPS.fetch_add(1, Ordering::Relaxed);
    Some(stub)
}

/// SSE4a instructions done in the handler.
pub static SSE4A: AtomicU64 = AtomicU64::new(0);

/// Inserts the low `len` bits of `src` (64 for 0) into `dst` from bit `index`, as `insertq`.
fn insert_bits(dst: u64, src: u64, len: u32, index: u32) -> u64 {
    let mask = if len == 0 { u64::MAX } else { (1u64 << len) - 1 };
    let field = mask.wrapping_shl(index);
    dst & !field | (src & mask).wrapping_shl(index)
}

/// The `len` bits (64 for 0) of `v` from bit `index`, as `extrq`.
fn extract_bits(v: u64, len: u32, index: u32) -> u64 {
    let mask = if len == 0 { u64::MAX } else { (1u64 << len) - 1 };
    v.wrapping_shr(index) & mask
}

/// Does the AMD-only SSE4a instruction at `at` on `context`'s registers, and gives its length:
/// `extrq xmm, len, index` (66 0f 78 /0 ib ib), `extrq xmm, xmm` (66 0f 79 /r), `insertq xmm,
/// xmm, len, index` (f2 0f 78 /r ib ib) and `insertq xmm, xmm` (f2 0f 79 /r), with a REX
/// prefix for the upper registers. Only the low 64 bits of the destination change; AMD leaves
/// the upper ones undefined.
///
/// # Safety
/// `context` is the faulting thread's; `at` its `rip`, in the title's code.
unsafe fn sse4a(context: &mut CONTEXT, at: usize) -> Option<u64> {
    if !in_title(at, 8) {
        return None;
    }
    // SAFETY: the title's code, readable.
    let code = unsafe { std::ptr::read(at as *const [u8; 8]) };
    let prefix = code[0];
    let mut i = 1;
    let rex = if code[i] & 0xf0 == 0x40 {
        i += 1;
        code[i - 1]
    } else {
        0
    };
    if code[i] != 0x0f || !matches!(code[i + 1], 0x78 | 0x79) {
        return None;
    }
    let op = code[i + 1];
    let modrm = code[i + 2];
    i += 3;
    if modrm >> 6 != 3 {
        return None;
    }
    let reg = usize::from(modrm >> 3 & 7) | if rex & 4 != 0 { 8 } else { 0 };
    let rm = usize::from(modrm & 7) | if rex & 1 != 0 { 8 } else { 0 };
    // SAFETY: Xmm0 to Xmm15 follow one another in the context.
    let xmm = unsafe {
        std::slice::from_raw_parts_mut((&raw mut context.Anonymous.Anonymous.Xmm0).cast::<[u64; 2]>(), 16)
    };
    match (prefix, op) {
        (0x66, 0x78) if modrm >> 3 & 7 == 0 => {
            let (len, index) = (u32::from(code[i] & 63), u32::from(code[i + 1] & 63));
            i += 2;
            xmm[rm][0] = extract_bits(xmm[rm][0], len, index);
        }
        (0x66, 0x79) => {
            let ctl = xmm[rm][0];
            xmm[reg][0] = extract_bits(xmm[reg][0], (ctl & 63) as u32, (ctl >> 8 & 63) as u32);
        }
        (0xf2, 0x78) => {
            let (len, index) = (u32::from(code[i] & 63), u32::from(code[i + 1] & 63));
            i += 2;
            xmm[reg][0] = insert_bits(xmm[reg][0], xmm[rm][0], len, index);
        }
        (0xf2, 0x79) => {
            let ctl = xmm[rm][1];
            xmm[reg][0] = insert_bits(xmm[reg][0], xmm[rm][0], (ctl & 63) as u32, (ctl >> 8 & 63) as u32);
        }
        _ => return None,
    }
    Some(i as u64)
}

/// Handles an illegal instruction exception at `context`'s `rip`: true if it was one of the
/// console's that ArcLab does, and the thread may go on with the context as it is now.
///
/// # Safety
/// `context` is the faulting thread's, from the exception.
pub unsafe fn handle(context: &mut CONTEXT) -> bool {
    let at = context.Rip as usize;
    if !in_title(at, 3) {
        return false;
    }
    // SAFETY: the title's code at the faulting address, mapped and readable.
    let first = unsafe { std::ptr::read(at as *const [u8; 3]) };
    match first {
        CLZERO => {
            if in_title(at, 12) {
                // SAFETY: as above, 12 bytes.
                let code = unsafe { std::ptr::read(at as *const [u8; 12]) };
                if let Some(cmp) = loop_shape(&code)
                    // SAFETY: a `clzero` loop of the title's.
                    && let Some(go) = unsafe { rewrite_loop(at, cmp) }
                {
                    context.Rip = go as u64;
                    return true;
                }
            }
            // Done here: the line `rax` is in, zeroed.
            let line = context.Rax as usize & !63;
            // SAFETY: the title zeroes its own memory with it, as the console would.
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, 64) };
            context.Rip += 3;
            DONE_HERE.fetch_add(1, Ordering::Relaxed);
            true
        }
        _ if first[0] == 0x66 || first[0] == 0xf2 => {
            // SAFETY: the faulting thread's context and the title's code at its `rip`.
            let Some(len) = (unsafe { sse4a(context, at) }) else {
                return false;
            };
            context.Rip += len;
            let n = SSE4A.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 2 || n.is_power_of_two() && n >= 1024 {
                tracing::info!(
                    n,
                    at = format_args!("{at:#x}"),
                    "SSE4a (AMD only) done in the handler: extrq/insertq"
                );
            }
            true
        }
        MONITORX | MWAITX => {
            let _one = REWRITE.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: the instruction no thread gets past; only its last two bytes change.
            if unsafe { std::ptr::read(at as *const [u8; 3]) } == first
                && unsafe { store_atomic(at + 1, &NOP3[1..]) }
            {
                WAITS.fetch_add(1, Ordering::Relaxed);
            } else if unsafe { std::ptr::read(at as *const [u8; 3]) } == first {
                // Not rewritten: stepped over, each time.
                context.Rip += 3;
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's loop at title+0x4e8aa70.
    const TITLE_LOOP: [u8; 12] = [
        0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x4c, 0x39, 0xd0, 0x72, 0xf4,
    ];

    #[test]
    fn sse4a_bit_fields_are_amds() {
        // insertq xmm0, xmm1, 16, 16 (title+0x2e7ff1): xmm1's low 16 bits into bits 16-31.
        assert_eq!(
            insert_bits(0x1111_2222_3333_4444, 0xaaaa_bbbb_cccc_dddd, 16, 16),
            0x1111_2222_dddd_4444
        );
        assert_eq!(
            insert_bits(0, u64::MAX, 0, 0),
            u64::MAX,
            "a length of 0 is 64 bits"
        );
        assert_eq!(extract_bits(0x1111_2222_3333_4444, 16, 16), 0x3333);
        assert_eq!(extract_bits(0x8000_0000_0000_0001, 0, 0), 0x8000_0000_0000_0001);
    }

    #[test]
    fn the_titles_loop_is_known() {
        assert_eq!(loop_shape(&TITLE_LOOP), Some([0x4c, 0x39, 0xd0]));
        assert_eq!(compared([0x4c, 0x39, 0xd0]), Some(10));
        assert_eq!(compared([0x48, 0x39, 0xc8]), Some(1), "cmp rax, rcx");
        assert_eq!(compared([0x48, 0x39, 0xc0]), None, "cmp rax, rax is no loop");
        let mut other = TITLE_LOOP;
        other[10..].copy_from_slice(&[0x72, 0xf0]);
        assert_eq!(loop_shape(&other), None);
    }

    /// Runs the loop code (with a return at its end) on `rax` and the compared register set
    /// by `asm!`: what `rax` and `rcx` are after it, and the carry flag.
    fn run(cmp: [u8; 3], rax: usize, limit: usize) -> (usize, usize, bool) {
        let code = loop_code(cmp, &[0xc3]).unwrap();
        // SAFETY: fresh executable memory for the code.
        let at = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as usize;
        assert_ne!(at, 0);
        // SAFETY: the code fits; it is ours.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
        let (out, rcx, carry): (usize, usize, u8);
        match compared(cmp).unwrap() {
            // SAFETY: the code zeroes lines from `rax` to `limit` (a buffer of the test's) and
            // keeps every other register.
            10 => unsafe {
                std::arch::asm!(
                    "mov rcx, 0x1234",
                    "call {f}",
                    "setc r8b",
                    f = in(reg) at,
                    out("r8b") carry,
                    inout("rax") rax => out,
                    in("r10") limit,
                    out("rcx") rcx,
                    clobber_abi("system"),
                )
            },
            // SAFETY: as above, with the limit in rcx.
            1 => unsafe {
                std::arch::asm!(
                    "call {f}",
                    "setc r8b",
                    f = in(reg) at,
                    out("r8b") carry,
                    inout("rax") rax => out,
                    inout("rcx") limit => rcx,
                    clobber_abi("system"),
                )
            },
            _ => unreachable!(),
        }
        (out, rcx, carry != 0)
    }

    #[test]
    fn the_loop_zeroes_whole_lines_and_leaves_what_the_titles_does() {
        let mut buffer = vec![0xffu8; 1024];
        let base = buffer.as_mut_ptr() as usize;
        let start = base.next_multiple_of(64);
        // From the middle of a line to the middle of another: lines 0-3 zeroed.
        let (rax, rcx, carry) = run([0x4c, 0x39, 0xd0], start + 5, start + 200);
        assert_eq!(rax, start + 5 + 4 * 64, "rax as the title's loop leaves it");
        assert_eq!(rcx, 0x1234, "the scratch register comes back");
        assert!(!carry, "the last compare found rax at or past the limit");
        let at = |i: usize| buffer[start - base + i];
        assert!((0..256).all(|i| at(i) == 0));
        assert!((256..320).all(|i| at(i) == 0xff), "nothing past the last line");
        // Compared with rcx: the scratch is rdx, and rcx keeps the limit.
        let (rax, rcx, _) = run([0x48, 0x39, 0xc8], start + 320, start + 321);
        assert_eq!((rax, rcx), (start + 384, start + 321));
        assert!((320..384).all(|i| at(i) == 0));
    }
}
