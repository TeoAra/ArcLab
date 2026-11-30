# Milestone 3: the graphics device, written for the Arc B580

Milestone 3 writes the console's Direct3D 12 (`d3d12_xs.dll`) on the PC's, in
`crates/arclab-gpu`, from scratch and for the Intel Arc B580. The console's object layouts,
method slots and argument shapes come from the VIctory projects' notes; the code and the
choices for the B580 are ArcLab's.

It is built the way milestones 1 and 2 were: every console method ArcLab has not written
logs its object, offset, name and first arguments and fails, so each run of the title says
what to write next. A run is

```powershell
.\target\release\arclab.exe run 'C:\path\to\game_scarlett_master.exe' --seconds 45 --log run.log
```

and the graphics lines are in the live trace next to the report (`run.live.txt`).

## Where the title gets to

The title's whole graphics start-up runs on ArcLab's objects, up to its pipelines:

| Step | What the title does | ArcLab |
|---|---|---|
| Device | `D3D12XboxCreateDevice` as `ID3D12Device11`, version 2.4 | the console device (0x58 bytes), on the B580 |
| Memory | `GetCustomHeapProperties` for the default, upload and readback heaps | the console's answers: one pool (L0) |
| Queues | 1 direct, 4 compute (`CreateCommandQueueX`, pipes 1-3 and queue 1 of pipe 0), later 1 copy | one B580 queue each, same type |
| Fences, allocators, lists | a fence; a list (and its allocator) for each of the first five queues, each synced once at the top and bottom of the pipe | B580 fences, allocators and lists |
| DXGI | device → adapter → output → display modes | the PC display's mode |
| Frame pacing | interval 33,333 µs (30 a second), period 3 | ArcLab's frame clock |
| Descriptors | sizes; 5 heaps; null and buffer views | records of ArcLab's (below) |
| Resources | a 174 MB buffer pool at its own address; back buffers | resources at addresses; committed ones from the title's allocator |
| Queries, indirect | 4 occlusion heaps of 2,460; 5 command signatures | descriptions kept |
| Page pool | 63,632 pages of 64 KiB (3,977 MiB), registered with the device | recorded |
| Root signatures | `D3D12SerializeVersionedRootSignature`, `CreateRootSignature` | the PC's serializer and deserializer |
| Texture layouts | `xg_xs.dll` (`XGCreateTextureComputer`) | ported service, over `arclab-formats` |
| Pipelines | 327 calls to device method 0x1c8, 10 to 0x1f0, 9 to 0x218, 6 to 0x2b0 | **next**: needs the shader translator |

## Measured facts

- **The B580**: 12,118 MB of video memory, shader model 6.8, waves of 16-32 lanes, binding
  tier 3, tiled resources tier 4, mesh shaders, ray tracing 1.1, Resizable BAR (GPU upload
  heaps). The display it drives: 1920x1080 at 240 Hz.
- **The console the title targets**: a 33.3 ms frame interval (30 frames a second), the
  Series S model ArcLab presents.
- **Back buffers**: two 3840x2160 and two 1920x1080, R8G8B8A8, render target and unordered
  access, made with the console's `CreateCommittedResource3` (device method 0x3f8) and the
  heap flag that allows display. The title gives them a block of its own memory (82 MB, or
  64 MB by a check of its own) through its `XMemAlloc` hook, and asserts afterwards that they
  filled it to within 2 MB (title+0x247af25). Memory ArcLab allocated itself left the block
  unused and stopped the title there; from the title's allocator, with the graphics
  allocator's attributes, the four take 80.6 MB and the check passes.
- **The view heap**: 1,245,184 records of 32 bytes (38 MB), shader visible, placed in the
  title's own memory; sampler heaps of 128, render target views 4,096, depth views 2,048.
- **The page pool**: the title's main GPU memory, 3,977 MiB of 64 KiB pages mapped at one
  address and handed to the device, which maps them into tiled resources by page index.
- **Calling convention**: methods that return a structure (`GetCustomHeapProperties`,
  `GetResourceAllocationInfo`) take the pointer for it first, before the object, as calls
  through C function pointers do; small structures (descriptor handles) come back as values.

## Choices for the B580

**One B580 object behind each console object.** A queue, fence, allocator or list of the
title's is one of the B580's of the same type, made when the title makes its own.

**The card's own timeline.** The title's queues signal and wait on B580 fences, and the
value the title reads in memory follows them; the processor does not wait for the card
between submissions. (The reference layer ran each submission and waited for it: the card
was busy about half of each frame.)

**Frame pacing that never adds waiting.** Events happen once per interval on an absolute
clock; a frame later than its interval finds its next event already past and goes on at
once. On the B580 the title's frames will take longer than 33 ms for a while yet.

**60 Hz at most in the mode list.** The title allows frame intervals the listed rate
allows; above 60 it would only ask for frames it cannot make.

**Descriptor records that carry their view.** A record is 32 bytes (samplers 16; render
target and depth views 128, ArcLab's own): the slot of the view's B580 descriptor (0 until
made; slot 0 will be a null view, as a zeroed record means), a tag, the view's number in
ArcLab's table (every distinct view once), and for buffer views the address and length. The
title copies records itself, a whole record at a time, so a record has to carry everything.
**To decide with the translator (M4)**: the translator inherited from the VIctory projects
indexes the PC's descriptor heap at the title's own positions, so the PC heap must mirror
the title's 1.2 million records slot for slot; the VIctory projects measured that mirroring
at about 13 ms of processor time a frame. The alternative the records allow: translated
shaders read the record's B580 slot and index the B580 heap with it, so the title's copies
are the only work. That costs one load per descriptor on the card and none on the
processor; it is to be measured once draws run.

**The title's memory on the card.** The title's graphics memory (the 3,977 MiB page pool,
the 174 MB buffer pool, back buffers, render targets) is less than the B580's 12 GB, so all
of it can live in video memory. The plan, to be checked against what the title is measured
to write: the page pool as one B580 heap whose tiles follow the title's page mappings
(the console's 64 KiB pages and D3D12's 64 KiB tiles match); what the processor writes into
pages (streamed textures, buffers) sent to the card by changed page; textures converted from
the console's tiled layouts (`arclab-formats`) into the B580's.

**The B580's own timestamps.** The title times its frames with timestamp queries and sizes
its dynamic resolution by them; they should be the B580's real times, so that the title
adapts its resolution to this card.

## Brought in from the VIctory projects

GPU-independent console knowledge, with its source named in each file's first line:
`crates/arclab-formats/src/texture.rs` (the console GPU's texture layouts; AMD's addrlib
notice kept) and `crates/arclab-services/src/modules/xg.rs` (`xg_xs.dll`).

## Fixed on the way

- **The title's own placeholders** (`arclab-system`'s XMem): the title reserves a
  placeholder itself, splits it with `VirtualFree` and fills the pieces with placeholders for
  physical pages at fixed addresses. ArcLab tracked only its own placeholders, so the
  title's mappings there failed. It now tracks the title's too; the test
  `the_titles_own_placeholder_is_split_filled_and_mapped` replays the title's sequence and
  fails without the change.
- **Crash reports**: the registers, and the faulting thread's callers unwound with the
  function tables (the title's are registered when it is mapped).

## The title's frame loop runs (second part of the milestone so far)

From 0.7 s to 17.7 s of running, in steps each measured first:

| What stopped the title | What was done |
|---|---|
| `clzero` (AMD only) on an Intel processor: illegal instruction | `arclab-loader`'s `console_cpu`: the title's `clzero` loops rewritten, at their first fault, as jumps to the same loops with plain stores (registers and flags as the title's leave them; tested by running the code); `monitorx`/`mwaitx` made no-ops |
| `GetResourceAllocationInfo2` (0x360) not written: the title asserts sizes under 4 GiB | console sizes from `arclab-formats` |
| A fence never signaled: after 30 s the title's watchdog wrote to address 0 | the GPU timeline: submissions on the B580 queues, `Signal`/`Wait` on B580 fences, and a thread that moves fence values in memory and does the lists' "write when done" values when the card gets there |
| The console's audio hardware (`AcpHal.dll`, `xapu.dll`, `chad.dll`) | ported services |
| The title's own libraries | `title_dll`: mapped, bound by the same rules (their exports bound straight), given their own TLS slots, attached before the title; `GetProcAddress` on them answered from their export tables (Windows' does not know them) |
| C++ exceptions from the title's images thrown with image base 0 | ArcLab's `_CxxThrowException` gives the base of the images it mapped; crash reports name a C++ exception's type and message |
| AMD's FSR upscaler (`amd_fidelityfx_upscaler_xbox.dll`) | `CreateCommittedResourceX` (0x260), `GetDesc`, `Map`, `GetCopyableFootprints`, `XMemGetWorkingSetStatistics` (the title's own pages as what is used, not the process's commit) |
| The network (`ws2_32`, `winhttp`) | ported `net`: a console without a network cable, loopback only |
| Pipelines | the title's side: shaders and descriptions kept; the B580's is next |

At 17.7 s the title records thousands of draws and dispatches a second and presents about
25 frames a second, with nothing missing among its imports. Nothing is drawn yet: the
recorded commands do nothing on the B580.

It then stops on an assert of its own on its main thread (title+0x4dcbc9d): a 96 KiB stream
of the title's is full (80 bytes left, 1,728 to write). Measured not to come from the frame
statistics (now answered) or the network (now ported): to find what fills it.

## Drawing on the B580, stage 1: presenting

- **The title's textures on the card** (`texture.rs`): a B580 texture for each title texture
  a command needs, kept by address and description, made in the title's format or a stand-in
  where the B580 refuses it (R9G9B9E5 → RGBA16F, B5G5R5A1 and B4G4R4A4 → RGBA8, as the VIctory
  projects measured), and moved to the state each use needs (the title's barriers name the
  console's layouts and are not followed).
- **Render target views** (`descriptor.rs`): a B580 view for each distinct view of the
  title's, made the first time a command uses its record.
- **Clears**: `ClearRenderTargetView` on the B580 lists. The title clears its 3840x2160 and
  1920x1080 targets to transparent black.
- **Presenting** (`present.rs`): the first plane of `PresentX` (the 1920x1080 R8G8B8A8 back
  buffer) copied into a flip-model swap chain on the title's window (found by the services'
  property on it) and shown. The window shows the black the title cleared to: nothing else is
  drawn on the card yet.

## Next

1. Drawing on the B580, stage 2: pipelines through the shader translator (`arclab-shader`)
   and their B580 root signatures; the draw state (render targets, viewports, scissors, root
   parameters, vertex and index buffers); draws and dispatches. Buffers in the title's memory
   need their B580 side for this (the memory plan above), and descriptors the decision
   between mirroring the title's heap and the shaders following the records' B580 slots.
2. Stage 3: textures the title fills (its video frames, its menus) uploaded from its memory,
   converted from the console's tiled layouts.
3. The stream that fills at 17.7 s.
4. Device methods 0x1c8 and 0x218 (336 pipelines at start-up the VIctory projects never made).
