//! What serves each of the title's imports at milestone 1.
//!
//! - The C and C++ runtime (`api-ms-win-crt-*`, `vcruntime140*`, `msvcp140`) is bound
//!   straight to the PC's own copy: those modules export data as well as code (vtables,
//!   static members), so their slots must hold the real addresses, and their calls are too
//!   many to log. The runtime's exit family is the exception: ending the title must not end
//!   ArcLab.
//! - Windows core functions (`api-ms-win-core-*`) and `bcrypt` are forwarded through a
//!   logging thunk, except those emulated (the title must find itself, not ArcLab) and
//!   those refused at this milestone (writing or moving files, named pipes, error reports).
//! - Windows modules the console shares with the PC (cryptography, the registry, the window
//!   and its messages, Media Foundation) are forwarded through a logging thunk.
//! - Everything else (the console's own modules not served yet, the network) is missing:
//!   the call returns a value that means failure where the function's result type allows
//!   one.

use crate::emulate::Emu;

/// What serves one import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// The PC's function, bound straight into the address table.
    Direct,
    /// The PC's function, through a logging thunk.
    Forward,
    /// An ArcLab function, through a logging thunk.
    Emulate(Emu),
    /// A console function `arclab-system` serves (its address), through a logging thunk.
    Provide(usize),
    /// An address bound straight into the address table, no thunk: an export of one of the
    /// title's own libraries (it may be data), or a function of ArcLab's that must be what the
    /// title calls itself (`cxx::throw`, which raises an exception from the caller's frame).
    Library(usize),
    /// Nothing, through a logging thunk: returns this value.
    Missing(u64),
}

/// `E_NOTIMPL`, for functions that return an `HRESULT`.
pub const E_NOTIMPL: u64 = 0x8000_4001;
/// `ERROR_CALL_NOT_IMPLEMENTED`, for functions that return a Win32 error code.
pub const NOT_IMPLEMENTED: u64 = 120;

/// The rule for `function` of `module` (lower case, with `.dll`).
pub fn decide(module: &str, function: &str) -> Rule {
    // C++ throws, with the base of the title's images, which Windows does not know (`cxx`).
    if module == "vcruntime140.dll" && function == "_CxxThrowException" {
        return Rule::Library(crate::cxx::throw as *const () as usize);
    }
    if let Some(e) = Emu::for_import(module, function) {
        return Rule::Emulate(e);
    }
    if let Some(address) = arclab_gpu::provided(module, function) {
        return Rule::Provide(address);
    }
    if let Some(address) = arclab_system::provided(module, function) {
        return Rule::Provide(address);
    }
    // The services ported from the VIctory projects (module look-ups, files on the console's
    // drives, the life cycle, the game runtime).
    if let Some(address) = arclab_services::provided(module, function) {
        return Rule::Provide(address);
    }
    // Winsock and WinHTTP: the ways off the machine are the services' (`net`: a console
    // without a network cable, loopback only; by name and by ordinal), the rest is the PC's.
    if matches!(module, "ws2_32.dll" | "winhttp.dll") {
        return Rule::Forward;
    }
    if module == "api-ms-win-crt-runtime-l1-1-0.dll" {
        return Rule::Forward;
    }
    if module.starts_with("api-ms-win-crt-")
        || matches!(module, "vcruntime140.dll" | "vcruntime140_1.dll" | "msvcp140.dll")
    {
        return Rule::Direct;
    }
    // The core API sets, and `kernel32.dll` by name, as the title's libraries import its
    // basics (their C++ runtime's start: the security cookie's sources, `InitializeSListHead`).
    if module.starts_with("api-ms-win-core-") || module == "kernel32.dll" {
        return if refused(function) {
            Rule::Missing(missing_value(module, function))
        } else {
            Rule::Forward
        };
    }
    // Windows modules the console shares with the PC: cryptography, the registry (but the
    // console's own keys, which the services answer), the window and its messages (the
    // host's desktop window stands in for the console's one window), Media Foundation for
    // local video. The network stays missing.
    if module.starts_with("ext-ms-win-rtcore-ntuser-")
        || matches!(
            module,
            "bcrypt.dll" | "advapi32.dll" | "mfplat.dll" | "mfreadwrite.dll"
        )
    {
        return Rule::Forward;
    }
    // The title's own libraries, in its folder (`title_dll`).
    if let Some(address) = crate::title_dll::export(module, function) {
        return Rule::Library(address);
    }
    Rule::Missing(missing_value(module, function))
}

/// Windows core functions the title may not use at milestone 1: they change files, talk
/// to other processes or report errors outside the process.
fn refused(function: &str) -> bool {
    matches!(
        function,
        "CreateDirectoryW"
            | "DeleteFileW"
            | "RemoveDirectoryW"
            | "MoveFileExW"
            | "SetFileAttributesW"
            | "SetFileTime"
            | "SetEndOfFile"
            | "SetNamedPipeHandleState"
            | "WaitNamedPipeW"
            | "WerRegisterFile"
            | "RegisterAppStateChangeNotification"
            | "UnregisterAppStateChangeNotification"
            | "RegisterAppConstrainedChangeNotification"
            | "UnregisterAppConstrainedChangeNotification"
    )
}

/// What a missing function returns: a failure its callers can see. Functions that return
/// an `HRESULT` get `E_NOTIMPL`, Win32 error codes `ERROR_CALL_NOT_IMPLEMENTED`; handles,
/// pointers and `BOOL`s get 0.
fn missing_value(module: &str, function: &str) -> u64 {
    let hresult_module = matches!(
        module,
        "d3d12_xs.dll"
            | "libhttpclient.gdk.dll"
            | "chad.dll"
            | "xapu.dll"
            | "xcrdapi.dll"
            | "xg_xs.dll"
            | "mfplat.dll"
            | "mfreadwrite.dll"
            | "gameinput.dll"
            | "acphal.dll"
    );
    let not_hresult = matches!(
        function,
        "MFGetSystemTime" | "HCTraceImplMessage" | "XGSuggestSwizzleMode"
    );
    if hresult_module && !not_hresult {
        return E_NOTIMPL;
    }
    // Registry functions and the app-state notifications return Win32 error codes.
    if module == "advapi32.dll" || function.starts_with("Register") || function.starts_with("Unregister") {
        return NOT_IMPLEMENTED;
    }
    0
}
