# Roadmap

Each milestone ends with something measurable on the target machine.

| | Milestone | Done when |
|---|---|---|
| M0 | **Foundation**: workspace, documents, launcher, reading the title's executable | `arclab inspect` reads `game_scarlett_master.exe` (**done 2026-11-30**: 10 sections, 587 imports from 68 modules, 598,282 relocations, two TLS callbacks) |
| M1 | **Load**: map the image at `0x140000000` (or relocate it), bind all 587 imports to stubs that log their calls, run the TLS callbacks and the entry point | The log lists the title's first system calls in order; no import is left unbound (**done 2026-11-30**: all 587 bound, the C runtime and the title's static constructors ran, 19 functions called; it stops at the console's `D3D12ConfigureVirtualMemoryX`, see [m1-load.md](m1-load.md)) |
| M2 | **Start**: the services the title calls before its first frame, beginning with the console's graphics virtual memory (`D3D12ConfigureVirtualMemoryX`), then memory (`xmem`), threads, files of its package, time, COM | The title creates its graphics device (**done 2026-11-30**: it opens its archives through DirectStorage, creates and shows its window, then calls `D3D12XboxCreateDevice`; see [m2-start.md](m2-start.md)) |
| M3 | **First frame**: graphics device, command lists, presentation, with the memory model of `architecture.md` from the start | The title's menu shows on the B580 (**part 1 done 2026-11-30**: the title's frame loop runs about 18 s, its clears run on the B580 and `PresentX` shows its back buffer; drawing is next, see [m3-graphics.md](m3-graphics.md)) |
| M4 | **Shaders**: translation of the programs of the menu and of the prison scene, with the B580 rules | The prison scene renders, and its base colour, depth and normal targets match the reference layer's |
| M5 | **Stable** | 15 minutes in the prison scene without device removal |
| M6 | **Fast**: two frames in flight, no per-frame copies | Card busy over 85 % of the frame; 15 fps or more in the prison scene at 1080p output |
| M7 | **Light**: the title's ray-traced lighting on Arc, converted for Xe2: its own acceleration structures and traversal on the B580's ray-tracing units. Ray tracing stays on: no stand-in, and no fix turns it off | Interiors, faces and reflections lit as the title intends |

Progress, measurements and what was ruled out are recorded in `docs/` as each milestone
moves.
