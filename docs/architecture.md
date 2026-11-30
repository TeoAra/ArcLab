# Architecture

ArcLab runs an Xbox Series title's own build on a Windows PC. This document is the design
and the reasons for it. The measurements it relies on are in
[target-machine.md](target-machine.md).

## Principles

1. **One target, measured.** The Intel Arc B580 on an ordinary processor comes first. Other
   cards are welcome, never at its expense, and nothing is tuned on a card nobody here can
   measure.
2. **The processor is the scarce resource.** On the target the card is idle half of each
   frame while the processor prepares and copies work. Every per-frame cost on the
   processor has a budget and a counter in the log.
3. **No per-frame copies of title memory.** On the console the processor and the GPU share
   memory. ArcLab places each kind of title memory where both sides can reach it without a
   copy: memory the title writes and the GPU reads in card memory the processor maps
   (Resizable BAR); memory the GPU writes and the title reads in system memory the card
   writes over the bus. What is tracked is what changed, not whole pages each frame.
4. **Two frames in flight.** The title's next frame is recorded and prepared while the card
   runs the current one; waits happen only where the title itself waits.
5. **Shaders for 32-lane waves.** Translation targets 32-lane waves; console programs that
   depend on 64-lane waves get an exact 32-lane form, not a request the driver refuses.
6. **Avoid the driver's weak paths.** The title's vertex shaders wrapped as mesh programs
   run as vertex shaders; raw accesses through typed `R32` views become typed accesses;
   `R9G9B9E5` textures are never copied into.
7. **Every run says where its time went.** The same frame account in every log: frame,
   preparation, copies, card busy by its own clock, waits.

## Parts

| Crate | Does | Status |
|---|---|---|
| `crates/arclab-image` | Reads the title's executable (PE32+): headers, sections, imports, exports, TLS, relocations | done |
| `crates/arclab-loader` | Maps the image, applies relocations, binds its imports (runtime, forwarded, emulated, missing), sets up its TLS, runs its TLS callbacks and entry point, reports its calls | milestone 1 ([m1-load.md](m1-load.md)) |
| `crates/arclab-system` | ArcLab's own console services: the console memory (`xmem`), the graphics virtual-memory configuration | milestone 2 |
| `crates/arclab-services` | The console services that do not involve the graphics card, ported from the VIctory projects: game runtime, drives, input, DirectStorage, audio, network | milestones 2 and 3 ([m2-start.md](m2-start.md)) |
| `crates/arclab-gpu` | The title's Direct3D 12 for Xbox on the PC's Direct3D 12, with the memory model above | milestone 3: device, timeline, clears and presenting; drawing next ([m3-graphics.md](m3-graphics.md)) |
| `crates/arclab-shader` | The console GPU's shader code (RDNA 2) to DXIL | ported from the VIctory projects; to connect to B580 pipelines |
| `crates/arclab-formats` | The console's data formats: GPU texture layouts, XMA2 audio | ported from the VIctory projects |
| `apps/arclab` | The `arclab` command | `inspect`, `run` |
| `launcher/arclab.ps1` | The launcher | `inspect`, `run` |

## The reference layer

VIctory-ArcLab runs the title today on the target machine. Its logs, captures and texture
dumps are the comparison point for every ArcLab milestone: the same scene must give the
same targets (base colour, depth, normals) before anything is called correct.
