//! C++ exceptions thrown by the title's code.
//!
//! MSVC's `_CxxThrowException` (in the PC's `vcruntime140.dll`) raises the exception with the
//! base of the image the thrown type's information lies in, which it asks Windows for
//! (`RtlPcToFileHeader`). Windows does not know the images ArcLab mapped itself (the title's
//! executable and its libraries), so it answers 0, and the frame handlers that look for a
//! `catch` read the thrown type through that 0 and match nothing: an exception the title
//! catches went uncaught (the AMD upscaler's, at its first call). ArcLab's own
//! `_CxxThrowException`, bound into the title's images, gives the base ArcLab knows.

use std::ffi::c_void;

use windows_sys::Win32::System::Diagnostics::Debug::{RaiseException, RtlPcToFileHeader};

/// `EH_EXCEPTION_NUMBER`: the code of an MSVC C++ exception.
const CXX_EXCEPTION: u32 = 0xe06d_7363;
/// `EH_MAGIC_NUMBER1`, the first of its parameters.
const MAGIC: usize = 0x1993_0520;
/// `EXCEPTION_NONCONTINUABLE`.
const NONCONTINUABLE: u32 = 1;

/// The base of the image holding `address`: one of the title's that ArcLab mapped, else one
/// Windows loaded; 0 for neither.
pub fn image_base_of(address: usize) -> usize {
    if address == 0 {
        return 0;
    }
    if let Some(base) = crate::run::title_image_containing(address) {
        return base;
    }
    let mut base = std::ptr::null_mut();
    // SAFETY: a look-up into our out value.
    unsafe { RtlPcToFileHeader(address as *const c_void, &mut base) };
    base as usize
}

/// `vcruntime140!_CxxThrowException(object, throw information)` for the title's images: as
/// the PC's, with the throw information's image base found by ArcLab. A rethrow (`throw;`)
/// passes no information, and none goes with it.
///
/// # Safety
/// Called by title code as its compiler calls `_CxxThrowException`.
pub unsafe extern "system" fn throw(object: *mut c_void, info: *const c_void) {
    let params = [
        MAGIC,
        object as usize,
        info as usize,
        image_base_of(info as usize),
    ];
    // SAFETY: raises the exception; the title's frame handlers take it from here.
    unsafe {
        RaiseException(
            CXX_EXCEPTION,
            NONCONTINUABLE,
            params.len() as u32,
            params.as_ptr(),
        )
    };
}
