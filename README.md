# ArcLab

**An Xbox Series (GDK) compatibility layer for Windows, written from scratch for the Intel
Arc B580 and low-end PCs.**

ArcLab runs a title's own Xbox Series build on a PC. It loads the console executable
(PE32+) into a Windows process, binds its imports to services written for Windows, answers
the console's system calls (memory, threads, files, the game runtime, audio, input,
DirectStorage), and puts the console's Direct3D 12 (`d3d12_xs.dll`) and the console GPU's
RDNA 2 shader code on the PC's Direct3D 12.

ArcLab is developed and measured with one title: the Xbox Series executable of
**Grand Theft Auto VI** (`game_scarlett_master.exe`). The numbers in this README and in
[docs/](docs) come from runs of that executable on the target machine below.

> **Status: milestone 3, part 3. Not playable; the title's menus and title screen draw on the B580.**
>
> With GTA VI's executable, ArcLab runs the title on the B580 at 1920x1080, about 28 frames a
> second, through its intro video, the Rockstar logo, its first-run setup (navigation, text
> size, subtitles, brightness), the legal notices and the privacy and terms screens, to its
> title screen (Lucia). There the loading of the story does not finish yet: the main thread
> waits on work that never ends. Text is missing letters, and there is no sound yet (the
> console's SHAPE mixing is not emulated).
>
> `arclab play` translates every shader of the title ahead of the run, showing how far it is,
> then runs the title; the frame rate is in the window's title. Details in
> [docs/m3-graphics.md](docs/m3-graphics.md).

## What works today

| Part | Status | Today |
|---|---|---|
| Reading the executable | ✅ | The PE32+ image: 10 sections, 587 imports from 68 modules, 598,282 relocations, two TLS callbacks (`arclab inspect`) |
| Loading | ✅ | The image mapped and relocated; every import bound in its IAT, none left missing; TLS set up; TLS callbacks and entry point run. The title's own libraries (Bink 2, AMD's FSR upscaler, XboxBvhBuilder, libHttpClient) mapped, bound, given their own TLS and attached |
| Console-only CPU instructions | ✅ | `clzero` loops (AMD only) rewritten at their first fault into the same loops with plain stores, so they run on Intel processors; SSE4a `extrq` and `insertq` (AMD only) done in the exception handler; `monitorx` and `mwaitx` made no-ops |
| Memory | ✅ | The console's graphics virtual memory and XMem: placeholders, physical pages, the title's own placeholders, working-set statistics of a Series S |
| System services (HLE) | ✅ | Threads, time, COM, the files of the title's package, XGameRuntime (`xgameruntime`), users, storage, input, DirectStorage with BCPack, audio (XMA2, Opus, the console's audio hardware), the network as a console without a cable |
| Graphics device (`d3d12_xs`) | 🟡 | Device, queues, fences, allocators, command lists, descriptor heaps, resources at the title's addresses, root signatures, query heaps, command signatures, pipelines, frame pacing and `PresentX`, on B580 objects and the card's own timeline. Output at 1920x1080 (`ARCLAB_OUTPUT` picks another of the title's modes, or `title` its own size) |
| Drawing on the B580 | 🟡 | The start screen draws: B580 pipelines from translated shaders, draws and dispatches, the title's memory read in place by the card (buffers, root views, descriptor records), rectangle lists, the scene and interface planes composed. Copies between resources are next |
| Shader translation | 🟡 | RDNA 2 (GFX10) code in DXBC/DXIL containers to DXIL, ported from the VIctory projects, feeding B580 pipelines; the title's descriptor records are read through views of their own |
| Textures | 🟡 | The console GPU's tiling and swizzle layouts are read (`arclab-formats`, `xg_xs.dll`); textures the title fills are detiled and copied to the card when their memory changes |
| Ray tracing | ❌ | Milestone 7 |

## Milestones

Each milestone ends with something measured on the target machine
([docs/roadmap.md](docs/roadmap.md)).

| | Milestone | Status |
|---|---|---|
| M0 | **Foundation**: workspace, documents, launcher, reading the title's executable | ✅ |
| M1 | **Load**: map the image, bind all 587 imports, run the TLS callbacks and the entry point ([m1-load.md](docs/m1-load.md)) | ✅ |
| M2 | **Start**: the services the title calls before its first frame, up to creating its graphics device ([m2-start.md](docs/m2-start.md)) | ✅ |
| M3 | **First frame**: graphics device, command lists, presenting; done when the title's menu shows on the B580 ([m3-graphics.md](docs/m3-graphics.md)) | 🟡 part 2: the start screen draws |
| M4 | **Shaders**: the menu's and the prison scene's programs translated with the B580 rules | ❌ |
| M5 | **Stable**: 15 minutes in the prison scene without device removal | ❌ |
| M6 | **Fast**: two frames in flight, no per-frame copies; 15 fps or more at 1080p output | ❌ |
| M7 | **Light**: the title's ray-traced lighting on Arc, converted for Xe2 (the B580's ray-tracing units); ray tracing stays on | ❌ |

## Built for the B580

Other layers were built and tuned on high-end NVIDIA and AMD cards with fast processors.
On a B580 with an ordinary processor they spend most of each frame waiting: in the
reference layer the card was busy about half of each frame while the processor prepared
and copied the next piece of work. ArcLab makes the choices that are hard to change later
with this machine in mind:

- **One B580 object behind each console object.** A queue, fence, allocator or command
  list of the title's is one of the B580's, made when the title makes its own.
- **The card's own timeline.** The title's queues signal and wait on B580 fences, and the
  values the title reads in memory follow them; the processor never waits for the card
  between submissions.
- **No copies of title memory every frame.** The card reads and writes the title's memory
  where it is, through heaps opened on the title's own allocations; only textures the title
  fills are copied, when their memory changes. At the start screen ArcLab uses 2.8 GiB of
  the card's memory, against the 11.1 GiB Windows budgets for it.
- **No mesh-shader path on Arc** for the title's vertex shaders that it wraps as mesh
  programs: they run as ordinary vertex shaders.
- **32-lane waves** as the base of shader translation.
- **Two frames in flight**, and frame pacing that never adds waiting.
- **Stand-in formats** where the B580 refuses the title's render targets (R9G9B9E5 becomes
  RGBA16F; 16-bit colours become RGBA8).
- **The B580's own timestamps**, so that the title sizes its dynamic resolution for this
  card.

### Measured on the B580

- Resizable BAR is available (GPU upload heaps): buffers can live in card memory and be
  written by the processor directly.
- Pipelines that require 64-lane waves are refused; the console runs most programs on
  64-lane waves, so translation must not depend on them.
- A shader-visible view heap holds about one million descriptors at most; the title's holds
  1,245,184 records.
- Raw accesses through typed `R32` views reach only a quarter of the buffer, so they become
  typed accesses.
- The card reads and writes title memory in place, through heaps opened on its addresses
  (`OpenExistingHeapFromAddress1`): from 64 KiB boundaries, within one allocation.
- Copies into `R9G9B9E5_SHAREDEXP` textures stop the card.
- Indirect mesh draws of the title's wrapped vertex shaders can fault inside the driver.

The measurements behind each choice are in [docs/architecture.md](docs/architecture.md)
and [docs/target-machine.md](docs/target-machine.md).

## Target machine

| | |
|---|---|
| Graphics | Intel Arc B580, 12 GB, driver 32.0.101.9175 |
| Processor | 8 cores, 16 threads, 2.6 GHz |
| Memory | 32 GB |
| System | Windows 11 |
| Console model presented to the title | Xbox Series S |

## How the code is laid out

About 94,000 lines of Rust in one workspace:

| Crate | Does |
|---|---|
| `apps/arclab` | The `arclab` command: `inspect`, `run` |
| `crates/arclab-image` | Reads the executable image (PE32+, x64): headers, sections, imports, exports, TLS, relocations |
| `crates/arclab-loader` | Maps the image and the title's libraries, applies relocations, binds imports by rules, sets up TLS, rewrites console-only CPU instructions, writes crash reports with the unwound callers |
| `crates/arclab-system` | Console services ArcLab writes itself: XMem, the graphics virtual memory |
| `crates/arclab-services` | The GDK's system services (HLE): XGameRuntime, files, DirectStorage and BCPack, audio, input, network |
| `crates/arclab-gpu` | The console's Direct3D 12 (`d3d12_xs`) on the PC's, written for the B580: device, queues, command lists, descriptors, resources, pipelines, presenting |
| `crates/arclab-shader` | The console GPU's shader code (RDNA 2 in DXBC/DXIL containers) to DXIL |
| `crates/arclab-formats` | The console's data formats: GPU texture layouts (tiling, swizzle), XMA2 audio |
| `launcher/arclab.ps1` | The launcher |

## Build and test

Requirements: Windows 10 or 11 and the Rust toolchain (`rust-toolchain.toml` pins it).

```powershell
cargo build --release
cargo test --workspace
```

`cargo test --workspace` runs 521 tests, all passing; 12 more are ignored by default
(benchmarks, tests that need reference files outside the repository, and probes of the
B580's limits).

## Running a title

You need the title's Xbox Series executable and its files. ArcLab contains no game files,
and it does not provide, link to or explain how to get any.

```powershell
.\launcher\arclab.ps1 inspect -Game 'D:\Games\Title\game_scarlett_master.exe'
.\launcher\arclab.ps1 run -Game 'D:\Games\Title\game_scarlett_master.exe' -Seconds 20
```

`inspect` lists what the title needs from the system; `run` loads it, runs it under
ArcLab's control and reports its calls. Or directly:

```powershell
.\target\release\arclab.exe run 'D:\Games\Title\game_scarlett_master.exe' --seconds 45 --log run.log
```

Reports and live traces go to `%LOCALAPPDATA%\ArcLab\logs` unless `--log` says otherwise
([docs/m1-load.md](docs/m1-load.md)).

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first: everything is
in English, every change that affects behaviour comes with a measurement, and no game
files, dumps or captures go into the repository.

## License and credits

ArcLab is free software under the GNU General Public License, version 3 or later
([LICENSE](LICENSE)). It builds on what the VIctory projects learned about the console and
the title, and ports some of their code that does not depend on the graphics card; each
ported file names its source, and [CREDITS.md](CREDITS.md) lists them all.

ArcLab is not affiliated with or endorsed by Microsoft, Intel, AMD, Rockstar Games or
Take-Two Interactive. Xbox, Xbox Series X|S and DirectX are trademarks of Microsoft;
Intel Arc is a trademark of Intel; Grand Theft Auto is a trademark of Take-Two
Interactive. The names are used only to say what ArcLab works with.
