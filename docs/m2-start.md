# Milestone 2: start

Done when the title creates its graphics device. **Reached on 2026-11-30**: the title
runs its start-up, opens its archives, creates and shows its window, then calls
`D3D12XboxCreateDevice` (milestone 3's subject), 0.27 s in, after 78 distinct system
functions.

```powershell
.\launcher\arclab.ps1 run -Game 'D:\Games\Title\game_scarlett_master.exe'
```

## What the run does now, in order

1. The C runtime and the title's static constructors (thousands of exit handlers).
2. `D3D12ConfigureVirtualMemoryX` (ArcLab: the graphics address range is user space).
3. `XMemVirtualAlloc`: two 24 GiB reservations for physical pages, 4.5 GiB of pools.
4. Its threads, semaphores, events and mutexes; its `WinMain`.
5. `xgameruntime.dll`, loaded as a pseudo module: `InitializeApiImplEx2`, then the runtime's
   areas through `QueryApiImpl`.
6. `GameInputCreate`: keyboard and mouse as devices.
7. `DStorageGetFactory`, then its archives through DirectStorage on the `G:` drive
   (`common.rpf`, `shaders.rpf`, `anim.rpf`, `data.rpf`, `levels.rpf`...).
8. Physical memory (220 and 297 MiB), the display's HDR state, the locale.
9. Its window: `RegisterClassExA`, `CreateWindowExA` (fitted to 1834x1032 on a 1920x1080
   screen), `ShowWindow`.
10. `D3D12XboxCreateDevice`: not served yet; the title stops itself with a breakpoint.

## What made it possible

### The title's thread-local storage (`arclab-loader/src/tls.rs`, `tls_dll.rs`)

An executable's code reads its thread-locals at index 0 of the TLS array without reading
`_tls_index` (an exe always has index 0). The title does it 53,246 times. With the title's
block elsewhere, those reads reached ArcLab's own block and wrote the title's
thread-locals over it: a virtual call through `-1`, then heap corruption.

- Each such load (`mov r64, gs:[0x58]`, nine bytes) becomes a call to a thunk that yields
  the address of the title's entry (`lea r64, [r64 + 8 * index]`), and the title's
  `_tls_index` is set to 0. (The VIctory projects' technique.)
- Replacing threads' TLS arrays by hand corrupted the heap when Windows rebuilt them. So
  ArcLab writes a small DLL whose TLS template is the title's and loads it: Windows gives
  it an index and every thread a copy, and keeps them through later module loads. Two
  findings on Windows 11 (26200): Windows assigns a loaded DLL its TLS only when the DLL has
  an import table, even an empty one (the VIctory projects' note; without one the index
  stayed 0), and it ignores a TLS directory's zero fill (the zeros go into the template).
- Title threads are real Windows threads; a trampoline runs the title's TLS callbacks when
  they start and end.

### The console's memory (`arclab-system/src/xmem.rs`)

Reservations of 64 KiB pages are Windows placeholders; physical pages are slices of
pagefile-backed sections, mapped and remapped by splitting and coalescing placeholders.
DirectStorage writes straight into physical pages through views of their own
(`page_window`, `write_physical`). Tested: map, partial remap, the same page at two
addresses, scatter, unmap, release, and DirectStorage's own tests over ArcLab's model.

### The services (`crates/arclab-services`)

Ported from the VIctory projects (GPL-3.0-or-later), as decided for this milestone: the
parts that do not depend on the graphics card. ArcLab's changes: graphics hooks are stubs
(`gpu.rs`) until milestone 3, the loader's hooks are ArcLab's (`loader.rs`), and the console
model defaults to the **Series S** (`console.rs`), the console whose settings suit a low-end
PC.

| Module | What it serves |
|---|---|
| `kernel` | module look-ups (pseudo modules such as `xgameruntime.dll`), debugger output |
| `files` | the console's drives over host folders (`G:` the title's folder, `T:` temporary files) |
| `lifecycle` | the window and the app-state notifications |
| `xgameruntime` and its areas | task queues, async calls, the user, the system, the game, the package, storage, saves, networking, the store, dialogs, speech, display |
| `xsystem` | the device type (`HKLM\...\CurrentVersion\OEM`), analytics |
| `gameinput` | GameInput: keyboard, mouse, pads |
| `rpcrt4` | UUIDs |
| `dstorage`, `formats/bcpack` | DirectStorage: files, queues, zlib and BCPack |

Their 121 tests pass on ArcLab (two adapted: the network module is not ported yet, and the
default console is the Series S).

### The loader's policy (`arclab-loader/src/policy.rs`)

1. ArcLab's own emulations, which keep the run in hand: exit, abort, `TerminateProcess`, the
   crash filter, the command line, thread creation, COM (refused).
2. `arclab-system`: the console memory, the graphics virtual-memory configuration.
3. `arclab-services`: everything above.
4. The C and C++ runtime, bound directly.
5. Windows functions forwarded through a logging thunk (core API sets, cryptography, the
   registry, the window and its messages, Media Foundation).
6. Missing: the console modules not served yet, the network.

## Tools added on the way

- A live trace (`%LOCALAPPDATA%\ArcLab\logs\run-<time>.live.txt`) written and flushed as
  things happen, so a process that dies at once still leaves it; `--trace-all` sends every
  call to it.
- Exceptions written there without the heap (it may be what broke), with the stack as
  `module+offset`.

## Known limits

- Title DLLs in the title's folder are not mapped yet.
- The network is missing; COM objects are refused.
- The title's TLS callbacks do not run for threads Windows starts on its own (they get the
  template, not the callbacks).
