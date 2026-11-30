# Milestone 1: load

`arclab run` maps the title's executable into ArcLab's process, binds its imports, sets up
its thread-local storage and runs its TLS callbacks and entry point on a thread of their
own. It then reports the order of the title's first calls and how the run ended.

```powershell
.\launcher\arclab.ps1 run -Game 'D:\Games\Title\game_scarlett_master.exe' -Seconds 20
```

The report is printed and written to `%LOCALAPPDATA%\ArcLab\logs\run-<time>.txt`. The
title's working directory is `%LOCALAPPDATA%\ArcLab\run`.

## How it works (`crates/arclab-loader`)

| Step | Module | What it does |
|---|---|---|
| Map | `map.rs` | Reserves the image's size at its preferred base (anywhere else if taken), copies headers and sections, applies base relocations if it moved (`reloc.rs`), registers its unwind data (`RtlAddFunctionTable`) so exceptions and C++ throws work in its code, then sets each section's protection |
| Bind | `bind.rs`, `policy.rs` | Every import gets a rule (below). Runtime imports are bound straight into the address table; all others get a 22-byte thunk |
| Thunks | `thunk.rs` | A thunk puts the import's index in `r11` and jumps to one dispatcher, which saves the argument registers, asks `bind::on_call` what to do, and jumps to the function that serves the call with the stack untouched, or returns a value |
| TLS | `tls.rs` | Gives the title the next free TLS index, and its thread an array of TLS blocks with the title's copy of its template; puts the thread's own array back before the thread ends |
| Run | `run.rs` | Runs the TLS callbacks and the entry point on a 16 MiB thread, waits for it to end or for the time limit, records exceptions, writes the report, and ends the process without running exit handlers |

## The binding policy

| Imports | Rule | Why |
|---|---|---|
| C and C++ runtime (`api-ms-win-crt-*`, `vcruntime140*`, `msvcp140`) | bound straight to the PC's copy | they export data (vtables, static members) as well as code, and are called too often to log |
| the runtime's start-up and exit functions (`api-ms-win-crt-runtime`) | forwarded through a thunk; `exit`, `abort`, `terminate` emulated | ending the title must not end ArcLab |
| Windows core (`api-ms-win-core-*`), `bcrypt` | forwarded through a thunk | logged, served by Windows |
| module and process functions (`GetModuleHandle*`, `GetModuleFileName*`, `GetProcAddress`, `GetCommandLineA`) | emulated | the title must find itself, not ArcLab |
| `LoadLibrary*`, `CreateThread`, `CoCreateInstance` | emulated: refused and written down | not at this milestone |
| `CreateFileW` | emulated: read-only opens forwarded, writes refused | no file is changed |
| file changes, named pipes, error reports, app-state notifications | missing | not at this milestone |
| everything else (the console's modules, network, media, windows, registry) | missing: `E_NOTIMPL` for functions that return an `HRESULT`, `ERROR_CALL_NOT_IMPLEMENTED` for Win32 error codes, 0 otherwise | the title cannot reach the network |

## First run (2026-11-30, `game_scarlett_master.exe`)

- Mapped at its preferred base `0x140000000` (185.0 MB, no relocation needed); 299,257
  functions of unwind data registered; TLS index 3, a 5,248-byte template, 2 callbacks.
- All 587 imports bound: 274 to the PC's runtime directly, 111 forwarded, 21 emulated,
  181 missing. Every runtime function the title imports exists on the PC.
- The C runtime started: security cookie (`GetSystemTimeAsFileTime`,
  `GetCurrentThreadId`, `GetCurrentProcessId`, `QueryPerformanceCounter`), `_initterm_e`,
  `_set_app_type`, `_configure_narrow_argv`, `_initialize_narrow_environment`, the C++
  library's lookup of `SleepConditionVariableCS` and `WakeAllConditionVariable` in
  `api-ms-win-core-synch-l1-2-0`, then the title's static constructors (`_initterm`).
- In them it opened `HKLM\Software\Microsoft\Windows NT\CurrentVersion\OEM` twice
  (missing; it went on) and called **`D3D12ConfigureVirtualMemoryX`** (missing,
  `E_NOTIMPL`), then stopped itself with a breakpoint at `title+0x1e1cfe9`, right after
  that call: the title cannot go on without it. 0.1 s, 19 distinct functions called.

So milestone 2 starts with the console's graphics virtual memory: `D3D12ConfigureVirtualMemoryX`
is the first function the title needs that only the console has.

## Known limits

- The title's TLS entry is lost if Windows loads another module with TLS later (it
  rebuilds every thread's array). At this milestone the title loads no modules.
- One thread: `CreateThread` is refused, so the title runs on its start-up thread alone.
- The title runs inside ArcLab's process; the policy, not a sandbox, keeps it from
  changing files, starting threads or reaching the network. The C runtime it shares with
  ArcLab can still write files relative to its working directory, which is ArcLab's own.
