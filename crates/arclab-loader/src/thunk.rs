//! Thunks: the code an import's address-table slot points to.
//!
//! Each import gets 22 bytes of machine code that put the import's binding index in `r11`
//! and jump to one shared dispatcher. The dispatcher saves the argument registers, asks
//! [`crate::bind::on_call`] what to do, restores them, and either jumps to the function
//! that serves the call (the stack, return address and stack arguments untouched) or
//! returns a value. The title's calling convention is the Windows x64 one; `r10` and `r11`
//! are scratch registers in it, so using `r11` changes nothing the callee sees.

use std::ffi::c_void;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc,
    VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::{LoadError, system};

/// What the dispatcher's handler returns to have it return a value instead of jumping:
/// the value is then in the first saved register slot.
pub const RETURN_VALUE: usize = 1;

// The dispatcher. Entered by a jump from a thunk, with the stack as the title's call left
// it (the return address on top, so rsp = 8 mod 16). Its frame: 0x20 bytes of shadow space
// for the handler, rcx/rdx/r8/r9 at 0x20, xmm0-xmm5 at 0x40 (xmm4/xmm5 for __vectorcall).
std::arch::global_asm!(
    ".globl arclab_dispatch",
    ".p2align 4",
    ".seh_proc arclab_dispatch",
    "arclab_dispatch:",
    "push rbp",
    ".seh_pushreg rbp",
    "mov rbp, rsp",
    ".seh_setframe rbp, 0",
    "sub rsp, 0xa0",
    ".seh_stackalloc 0xa0",
    ".seh_endprologue",
    "mov [rsp + 0x20], rcx",
    "mov [rsp + 0x28], rdx",
    "mov [rsp + 0x30], r8",
    "mov [rsp + 0x38], r9",
    "movdqu [rsp + 0x40], xmm0",
    "movdqu [rsp + 0x50], xmm1",
    "movdqu [rsp + 0x60], xmm2",
    "movdqu [rsp + 0x70], xmm3",
    "movdqu [rsp + 0x80], xmm4",
    "movdqu [rsp + 0x90], xmm5",
    "mov rcx, r11",
    "lea rdx, [rsp + 0x20]",
    "mov r8, rbp",
    "call {handler}",
    "cmp rax, {value}",
    "je 2f",
    "mov r11, rax",
    "mov rcx, [rsp + 0x20]",
    "mov rdx, [rsp + 0x28]",
    "mov r8, [rsp + 0x30]",
    "mov r9, [rsp + 0x38]",
    "movdqu xmm0, [rsp + 0x40]",
    "movdqu xmm1, [rsp + 0x50]",
    "movdqu xmm2, [rsp + 0x60]",
    "movdqu xmm3, [rsp + 0x70]",
    "movdqu xmm4, [rsp + 0x80]",
    "movdqu xmm5, [rsp + 0x90]",
    "mov rsp, rbp",
    "pop rbp",
    "jmp r11",
    "2:",
    "mov rax, [rsp + 0x20]",
    "mov rsp, rbp",
    "pop rbp",
    "ret",
    ".seh_endproc",
    handler = sym handler,
    value = const RETURN_VALUE,
);

unsafe extern "C" {
    fn arclab_dispatch();
}

/// Called by the dispatcher: `index` is the binding, `saved` the saved argument registers
/// (rcx, rdx, r8, r9, then xmm0-xmm5 as 16-byte slots), `frame` the dispatcher's frame
/// pointer (the caller's return address at `frame[1]`, stack arguments from `frame[6]`).
/// Returns the address to jump to, or [`RETURN_VALUE`] with the value in `saved[0]`.
extern "C" fn handler(index: usize, saved: *mut u64, frame: *const usize) -> usize {
    // A panic must not unwind into the dispatcher's frame.
    std::panic::catch_unwind(|| crate::bind::on_call(index, saved, frame)).unwrap_or_else(|_| {
        // SAFETY: the dispatcher's frame holds the saved registers.
        unsafe { *saved = 0 };
        RETURN_VALUE
    })
}

/// Bytes of one thunk, and the stride they are laid out at.
const THUNK_BYTES: usize = 22;
const STRIDE: usize = 32;

/// Executable memory holding one thunk for each binding index given. Never freed: the
/// title keeps the addresses in its import table.
#[derive(Debug)]
pub struct ThunkPage {
    base: usize,
    count: usize,
}

impl ThunkPage {
    /// Writes a thunk for each index, then makes the memory executable and read-only.
    pub fn new(indices: &[usize]) -> Result<Self, LoadError> {
        let size = (indices.len() * STRIDE).max(STRIDE);
        // SAFETY: a plain allocation, checked.
        let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        if base.is_null() {
            return Err(system("allocate memory for import thunks"));
        }
        let dispatch = arclab_dispatch as *const () as u64;
        for (i, &index) in indices.iter().enumerate() {
            let mut code = [0u8; THUNK_BYTES];
            code[0..2].copy_from_slice(&[0x49, 0xbb]); // mov r11, imm64
            code[2..10].copy_from_slice(&(index as u64).to_le_bytes());
            code[10..12].copy_from_slice(&[0x48, 0xb8]); // mov rax, imm64
            code[12..20].copy_from_slice(&dispatch.to_le_bytes());
            code[20..22].copy_from_slice(&[0xff, 0xe0]); // jmp rax
            // SAFETY: inside the allocation just made.
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), (base as *mut u8).add(i * STRIDE), THUNK_BYTES)
            };
        }
        let mut old: PAGE_PROTECTION_FLAGS = 0;
        // SAFETY: the allocation just made.
        unsafe {
            if VirtualProtect(base, size, PAGE_EXECUTE_READ, &mut old) == 0 {
                return Err(system("make import thunks executable"));
            }
            FlushInstructionCache(GetCurrentProcess(), base as *const c_void, size);
        }
        Ok(ThunkPage {
            base: base as usize,
            count: indices.len(),
        })
    }

    /// The address of the `i`-th thunk.
    pub fn address(&self, i: usize) -> usize {
        assert!(i < self.count, "thunk {i} of {}", self.count);
        self.base + i * STRIDE
    }
}
