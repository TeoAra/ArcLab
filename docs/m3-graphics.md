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

## Drawing on the B580, stage 2: pipelines, draws, memory in place

Each step measured first, on the B580:

- **Title memory in place** (`inplace.rs`). A probe (`cargo test -p arclab-gpu inplace --
  --ignored`) opened title memory made as `xmem` makes it (a view of a `SEC_RESERVE`
  section) and private memory as B580 heaps with `OpenExistingHeapFromAddress1`: 0.2-2.2 ms
  for 1-4 MiB, and the card read and wrote the title's bytes with no copy. While a heap
  stands, the view under it cannot be unmapped (error 87). Title memory a command names by
  address is opened in windows of 16 MiB boundaries; the debug layer said a placed buffer
  needs its heap on 64 KiB (`VirtualQuery` answers from the page asked, not from the start of
  the run of pages), so windows start on 64 KiB of the same allocation.
- **Pipelines** (`pipeline.rs`, `translate.rs`): made on first use, the shaders translated by
  their bytes (0.3-9 ms each), bound under the root signature the translation defines. In
  every run so far the B580 made every pipeline asked of it.
- **Descriptors through the title's records** (`mirror.rs`, `arclab-shader`'s `Records`).
  The B580 takes 1,000,000 views in a shader-visible heap and refuses 1,245,185 (probe
  `heap_sizes_the_card_takes`); the title's heap has 1,245,184 records. So the B580's heap
  cannot follow the title's slot for slot: translated shaders read the title's record at the
  index they compute (the title's heap in place, a root SRV) and take the B580 slot ArcLab
  wrote in it; the B580 heap holds each distinct view once (43 in a run's first 18 s), and
  the title's own copies of records cost the processor nothing. Buffer views and constant
  buffers have raw twins at 2^19 + slot; constant buffers are read as raw bytes, because
  thousands of the title's are not on 256 bytes, which a constant buffer view needs.
- **Draw state and draws** (`list.rs`): root constants for the user data, root views of the
  title's memory in place, vertex and index buffers in place, render target and depth views,
  viewports, scissors; draws and dispatches. Colour textures are made for simultaneous access
  (shaders pick them by index, so ArcLab cannot know which a draw reads); depth targets move
  to the depth state while bound.
- **A device removal, found with DRED** (`adapter::removed`): a draw read records past a
  1 MiB stand-in buffer (root views have no bounds). The stand-in is 64 MiB now and root views
  of title memory get windows 16 MiB past their address; no removal since.
- **Full HD** (`arclab-loader`'s `output.rs`): the title made its back buffers and targets at
  3840x2160. Its settings' size is applied at title+0x224352b, and the back buffer pool is
  checked at title+0x247af25 (the VIctory projects' notes); ArcLab writes 1920x1080 there
  (`ARCLAB_OUTPUT` for another of the title's sizes, `title` for its own). The targets it
  makes once its settings are applied (about 4 s in) are 1920x1080.
- **SSE4a**: the title runs `insertq` (AMD only) at title+0x2e7ff1; it is done in the
  handler and counted (`console_cpu.rs`).

A run now goes 18.3 s to the stream assert, with over 4,096 draws and dispatches run on the
B580, 172 windows of title memory (917 MiB) opened in place, and no device removal. The
frames it presents are still black (`ARCLAB_CAPTURE=<folder>` writes every 150th one): the
textures the title fills itself (video frames, menus) have a B580 side but nothing in it yet.

## Drawing on the B580, stage 3: the title's first screen

Each step measured first:

- **Rectangles.** The title's full-screen passes drew 4 pixels each (pipeline statistics,
  `ARCLAB_DRAW_STATISTICS=1`: 3 vertices, 3 primitives, 4 pixel shader runs a draw). They are
  the console's rectangle lists (pipeline topology type 19), and the title sets no topology
  for them (the debug layer: the list's topology was undefined). Rectangle pipelines now get
  the translator's rectangle stage (`rect_list_gs`), and a draw the title sets no topology for
  takes its pipeline's: 8,300,160 pixel shader runs a draw, the 3840x2160 target whole.
- **What the draws wrote** (`ARCLAB_DEBUG_CLEAR=1` clears to magenta): before, nothing; then
  black, from records that read as zeros.
- **The records in one allocation.** The title places its 38 MiB view heap over three of its
  physical allocations side by side (views of 10, 1 and 27 MiB), and the card opens a heap
  inside one allocation only: records past the first 10 MiB read as zeros (null views, black
  passes). `xmem::make_one_view` makes the heap one view of one section, with its bytes, when
  the title creates it (test `views_side_by_side_become_one_with_their_bytes`). Lists the
  title binds no heaps on read the heaps it bound last (the console's are the device's).
- **Textures the title fills** (`upload.rs`): those no GPU work writes are detiled from the
  title's memory (`arclab-formats`) and copied to the card at a queue's submission when a
  sample of their memory changed. 559 such textures in the first minute; a check costs about
  160 µs (it cost 115 ms while the committed memory of each was looked up every time).
- **Two planes.** `PresentX`'s plane descriptions are 72 bytes apart; the title presents its
  interface as a second plane (3840x2160) over its scene (1920x1080), composed as the console's
  display does, premultiplied (`compose.rs`).
- **The stream full at about 18 s**: a stopgap (`arclab-loader`'s `asserts.rs`): the assert
  of a per-frame stream of the title's goes on, the append dropped. Its two buffers are flushed
  by title+0x43a6b40 when a frame counter of the title's moves on, which is not found yet.
  With it the title runs on: runs of 75 s end by time.
- **The window**: the title's start screen, its interface in Italian ("SELEZIONATORE ACCOUNT
  (Y)  PLAYER (A)"), at about 28 frames a second. It waits there for the A button.

Tools added on the way: `ARCLAB_CAPTURE=<folder>` (every 150th presented frame and the first
targets drawn into, as BMP files), `ARCLAB_DRAW_STATISTICS=1` (the first draws' pipeline
statistics and what they read), `ARCLAB_DEBUG_CLEAR=1`, `ARCLAB_D3D12_DEBUG=1`, DRED on a
device removal, and every thread's callers on a crash or when the time runs out.

## Past the start screen: the first A, 2026-12-01

One run with Enter (the A button) pressed on the start screen, compared with runs left alone:

- **The A is taken.** At 9.5 s the title opens the world's packs (`core_restofworld001.rpf`,
  `core_restofworld.rpf` and their `ttdb` packs: ui, peds, props, loose textures, vfx);
  runs left alone stay on the start screen for 60 s and never open them.
- **The next screen is flat green**, (0, 135, 0) over the whole interface plane: what the
  BT.601 conversion of a picture whose Y, U and V are all zero gives. So that picture's
  planes are empty when it is shown.
- **The title stops at 13.1 s** on its assert at title+0x3e42541: title+0x3e42300 looks
  a 64-bit name up (`0x29db39a8e9fc1f17` in `rdi`) in a hash map of what is loaded, then in
  the packs' registry (title+0x4f66ac0, 256 packs), then does the same for a fallback name
  (`0xf98c39ca2f0cd62a`), and finds neither. It is not an allocation that failed.
  58 ms before, the title calls a command list's `CopyBufferRegion` (offset 0x78) for the
  first time, which ArcLab does not do yet. None of the DirectStorage workers had a read in
  flight at the stop.
- **Memory** (`adapter::report_memory`, every 150th presented frame, and the process from
  outside; a 60 s run left on the start screen): ArcLab uses 2.8 GiB of the card's own memory
  against the 11.1 GiB budget Windows gives it, and 0.9 GiB of PC memory the card reaches.
  The process has 7.3 GiB private and a 3.1 GiB working set, with 15.3 GiB of the PC's
  memory still free. In the run with the A, the title had asked for 4.6 GiB of physical
  pages and 349 reservations (41 GiB of addresses), and none of these was refused. Nothing
  measured so far is short of memory.

## Past the start screen, to the title screen (2026-12-01)

Each cause found with a measurement, then fixed:

- **The title's own texture packs went unfound.** It asks for `G:\.\data\ttdb\...`; under the
  run's `\\?\` root Windows takes `.` as a folder's name ("path not found"). Paths are now cleaned
  up as Windows cleans plain ones (`files.rs`, a test that fails without it): 52 packs registered
  at start instead of 6, and the name lookup that stopped the title at title+0x3e42541 finds its
  names.
- **The B580 was removed** (`DXGI_ERROR_INVALID_CALL`, no page fault). The debug layer, with a
  message callback that logs each error's callers as the call is made (`ARCLAB_D3D12_DEBUG=1`),
  named it: a view of 15 mips over a texture of 1, which `CreateShaderResourceView` cannot
  refuse. Views are now cut to the B580's texture, or left out when they cannot fit (`mirror.rs`,
  tested). Ruled out on the way: `CopyBufferRegion` (removed without it too), the intro video, the
  index-building race (the index built, the name still missing then).
- **Lists submitted again** while the card still ran them (allowed on the console, a removal on
  the PC): a list now waits for its last run first (two waits of 3.5 ms at most).
- **The console queue's page mapping copies** (`CopyPageMappingsBatchX`, 0xf8) and the lists'
  `CopyMemoryToMemoryX` (0x1f0) are done: pool pages aliased in the memory service (tested), copies
  by the card in place. Without them 16,384 draws read memory never mapped and the loading screen
  stayed dark; with them the videos show their pictures. Texture checks now hold title memory
  still and look again at what was remapped (a texture unmapped under the check faulted).
- **Tools:** trace points (`ARCLAB_TRACE`, with holds for timing experiments), title memory at a
  stop (`ARCLAB_PEEK`), log levels per module (`ARCLAB_LOG`), failed title file calls at debug,
  the videos the title opens (and `ARCLAB_SKIP_INTRO`), a thread dump that no longer faults.

Where it stops: on the title screen the story's loading does not finish (the main thread waits
in title+0x2250c0 on its own wake-up). Without the intro skip the story's packs are never opened.

## Shaders ahead of the run (2026-12-01)

`arclab warm` (and `arclab play`, before the run) translates the title's shaders into the cache
(`%LOCALAPPDATA%\ArcLab\cache\shaders`), on all threads but one, showing how far it is.

- **Every archive searched.** The title's 22 `.rpf` archives hold 150 GB, 147 GB of it in eight
  over 2 GiB (`levels.rpf` alone 76 GB). They are read 512 MiB at a time, each read keeping the
  last 80 MiB of the one before so that every record is whole in one read (tested with records
  across reads), and records are looked for 16 bytes at a time: the whole search took 116 s
  (1.3 GB/s, the disk's speed).
- **All the title's shaders are in `shaders.rpf`:** 26,503 records (its marker appears exactly
  that often), 25,889 different containers. The archives over 2 GiB hold none: `packs.rpf`'s one
  marker and one `SGD5` are chance bytes 370 MB apart, and no record there unpacks to a
  container. 25,694 are translated; the 195 refused are all `GS_VoxelizeGeneric_*`, containers
  whose only program is a geometry shader (the translator takes vertex, pixel, compute and mesh
  programs).
- **Searched once.** `sgd5-places.txt` in the cache's root keeps where each archive holds shaders
  (for every version of the translator), and `warmed.txt` in a version's folder the archives
  whose shaders are all in it: the next warm reads the 196 MB of `shaders.rpf` that hold
  shaders (1 s), and the ones after read nothing (0 s).
- **The frame rate in the window's title**, written from a thread of its own with a timeout:
  written from the presenting thread it waited on the title's window thread, the title froze
  about 5 s in, and its watchdog ended the run at 35 s (measured); now a 70 s run went on at 21
  to 30 frames a second.

## Past the title screen, into the story's loading (2026-12-01)

**Why the loading never ended: the audio engine, stopped 1.2 s in.** Followed with trace points
that stay (`ARCLAB_TRACE` `#0`), title memory through a pointer plus an offset (`ARCLAB_PEEK`
`*offset+add`, written when the time runs out too), and the title's code:

- The main thread waited in title+0x2250C0, at the start of an update callback (title+0x2431600),
  on its own semaphore, while a byte at title+0x7593E88 said the session's loading was going on.
  Threads waiting there are woken by the audio engine (title+0x43A6B40, run by its frame,
  title+0x6D8DA0): it releases the semaphore of each thread that has waited 3 of its frames.
- The engine's frame ran once, 1.2 s in. Its thread (title+0x1E95xxx) waited for the engine's
  lock (engine+0x3CED0); the lock word's owner (its high 32 bits) was a job worker, idle, which
  held it for ever.
- Just before, the engine's start asked COM for `MMDeviceEnumerator` (the audio endpoints'
  enumerator, `{bcde0395-e52f-467c-8e3d-c4579291692e}`), to count the render endpoints; ArcLab
  refused every COM class. The VIctory projects let the title call Windows' COM directly.

**Fixed:** that class comes from Windows (`emulate.rs`); the others are still refused and the
report says which were asked for and the answer. Measured in the next run: the engine's frame
runs about 64 times a second, the threads waiting on it wake every 16 ms, the story's loading
goes on (the card's memory from 3.3 GB to 13.9 GB in 20 s, the frame rate down to 1 to 5 during
it), and the sound plays, badly.

**Where it stops now:** 63 s in, a texture check wanted 6.08 GB of upload memory at once and
got none, and the B580 was removed (`DXGI_ERROR_DRIVER_INTERNAL_ERROR`, no page fault), with
13.9 GB of card memory used against a 10.8 GB budget.

**The intro video's stutter is not Bink's.** Bink (hooked and timed, `videos.rs`) decodes each
4K frame in 3 to 7 ms on its four threads (12 ms at most), moves on 30 frames a second, never
finds a frame not ready and skips none. The texture checks (`upload.rs`, costs every 2 s) take
about 6 ms each with 16,000 textures watched even when nothing changed, 250 ms every 64 checks
(the committed memory looked up again), and bring up 600 MB a second during the 4K video.

## Through the story's loading, to the first scene (2026-12-01)

- **The card's memory: textures the title placed over others are retired.** Measured first:
  66 s into the loading the B580 kept 32,768 textures for the title's, 12.9 GB, 5.1 GB of them at
  addresses where another texture already was; every B580 texture was kept for ever. Now a
  texture the title fills that a new one is placed over (any overlap of their console memory) is
  retired (`texture.rs`): its views become null views before the next submission (`mirror.rs`),
  and it is let go once every queue has passed what was submitted until then (`queue.rs`'s
  marks). Textures the card writes are kept. Measured: 100 s in, 61,440 textures made (24 GB),
  39,195 retired (15 GB), the card's memory at 8.6 GB against its 10.6 GB budget, no removal;
  about 10% of the retired ones were made again later (the title placed them once more).
- **Uploads in bounded pieces:** at most 256 MiB of upload memory a check; the rest waits for
  the next check (the loading changed 6.08 GB between two checks).
- **The committed memory of watched textures is looked up at phases of their own**, so that
  textures placed together are not all looked up in the same check.
- **The ray-tracing structure builder's memory:** the lists' method 0x4a0 (`(size,
  alignment) -> pointer`, memory the processor writes and the card reads at the same address,
  kept until the list is reset; the VIctory projects' notes) and the PC's `ResourceBarrier`
  (0xd0, the order of the work around it). Without them `XboxBvhBuilder.dll` wrote through
  `E_NOTIMPL` taken as a pointer, 110 s in.

**Where it stops now:** about 97 s in the title leaves the loading screen for its first scene
(the screen goes black) and draws it with methods ArcLab has not written: `ExecuteIndirect`
(0x1e8, thousands of calls), the console's `DispatchX` (0x280, counts in threads; the
ray-tracing structure builder's), `DispatchMesh` (0x408), the console's texture and resource
copies (0x2a8, 0x2b0), list method 0x1a8 and pipeline method 0x58. About 125 s in, the title
stops itself on purpose (title+0x23cf683, a write to address 0 with 0x4D8BD421 after a message
whose decoded text starts with "GPU"): GPU work it waits for never ends.

**The first scene's methods, written:**

- `ExecuteIndirect` (0x1e8): the title's command signatures have one argument each (measured:
  draw, indexed draw, dispatch, mesh dispatch and the console's 105, a dispatch of the same
  record by the VIctory projects' notes); draws and dispatches run through B580 signatures of
  their own (`query.rs`), arguments and counts read where the title's memory holds them.
  Indirect mesh dispatches are not written yet.
- `DispatchX` (0x280): with flag 0x20 the counts are threads; the B580 runs as many whole
  groups as hold them, the group size read from the program's `PSV0` (`pipeline.rs`). The
  structure builder dispatches 1 to 41 threads on groups of 32 and 64, so the B580 runs threads
  the console does not (counted in the log). Its programs read how many run along X from a
  user-data word the host fills (`USER_DISPATCH_THREADS_X`, the translator's, from the VIctory
  projects), and the threads past it leave; ArcLab filled it with 0 (all run) until now.
- The console's copies `CopyTextureRegionX` (0x2a8) and `CopyResourceX` (0x2b0): between two
  B580 textures of one format (whole subresources for depth), buffers in place; copies to or
  from a buffer's footprint are not written yet.
- The console's indirect argument 105 counts in threads too. Run as groups it hung the card
  half a second after the first one (measured three ways: with it the card hung, without it the
  card did not, but the frames stopped and the title stopped itself, as it needs that work). A
  program of ArcLab's (`threads.rs`, HLSL through FXC) turns each record into the threads along
  X and the groups that hold them, on the card; the title's program runs through a B580
  signature that first sets its `USER_DISPATCH_THREADS_X` word.
- Texture copies stay inside both B580 textures (subresource indices, mip sizes, whole blocks)
  and between textures of one shape; others are in the log.
- `ARCLAB_LEAVE_OUT=indirect,indirect_105,dispatch_x,copies` leaves those out, for finding what
  stops the card.

**Where it stops now:** with all of the above the card is no longer removed. The 105 records
are written by the card itself (zeros when the runs are recorded), converted on the card from
90.5 s on; the frames stop about 89 s in and the title stops itself about 20 s later, as when
those runs were left out. Its render thread waits in title+0x43C38A0 (on the renderer at
title+0x9C3B740) for something that does not come, and just before, compute lists waited for
values in memory, which ArcLab did not hold them for. Its five render workers (title+0x43C4140)
all sleep, waiting for work. With the 105 runs as groups the frames went on to 107 s, left out
or converted they stopped at 88 to 91 s: their results are needed, and converted they read
records not written yet.

- **Lists' waits for values in memory, held on the card.** A value another list writes when
  its work is done is written by ArcLab when the card passes that list's mark (`watch.rs`); a
  list waiting for it now makes its queue wait on the card for that mark (`queue.rs`), so the
  work that made its data is done first. Waits no pending write meets are in the log.
- A list keeps the textures its copies name until the card has run it: a texture retired while
  a list that names it was not yet submitted went before the list ran (a page fault on a
  resource and heap freed lately, in DRED's words, 108.8 s in).

With them the scene's draws run, and 124.7 s in the B580 was removed as hung
(`DXGI_ERROR_DEVICE_HUNG`; the lists DRED names had not begun). With the dispatches counted in
threads left out (`ARCLAB_LEAVE_OUT=dispatch_x`) the card was not removed, but the frames stopped
101 s in and the title stopped itself 124 s in, as before the methods were written: the
threads the console does not launch hung the card, and the builder's work is needed.

## Into the first scene (2026-12-02)

**What held the frame:** not the waits for values in memory, but the B580's compiler. The
B580 pipelines were made on the title's threads, the first time a command used them; the title
waited for the card's compiler there. Measured (run scene11, timed in `pipeline.rs`): 512 pipelines in
560 ms, but seven compute programs of 53 to 65 KB took 5.4 to 9.5 s each, one after another on
two of the five render workers (their stacks: title, `execute_indirect`, `pipeline::host`,
`CreateComputePipelineState`, the Intel compiler). The scene began 131.6 s in and the title
stopped itself 30 s later: its watchdog takes a frame that lasts 30 s for a hung card. The
VIctory projects met the same (their decision 0007).

- **B580 pipelines made by workers** (`pipeline.rs`): two thirds of the processors, 2 to 12
  (`ARCLAB_PIPELINE_WORKERS`), below the title's priority. A first use asks for the pipeline and
  waits until it is made or the frame's budget is spent: half a second from the frame's first
  wait, shared by the threads that wait (`ARCLAB_PIPELINE_WAIT_MS`). Past it the command is left
  out ("its B580 pipeline is still being made") and the pipeline is there in a later frame.
  Makes over half a second are in the log with their shaders, and those still going after 2, 4,
  8 s, with the worker's thread; the frame rate's line has the frame's waiting
  (`pipeline_wait_ms`) and the pipelines not made yet.
- **Windows of title memory a wider one replaces stay open** (`inplace.rs`). A window reopened
  wider at the same start replaced the narrower one in the map, and nothing else held it: its
  heap and buffer were freed while lists recorded with its card addresses had yet to run. DRED,
  run scene12, half a second into the scene: a page fault on a heap and a resource freed lately
  (`DXGI_ERROR_DEVICE_HUNG`). Windows were already kept for the run's life; the narrower ones
  are now too.
- **B580 objects named for DRED**: the title's textures (address, size, format, flags), the
  windows, the upload staging, the converted dispatches' memory.
- **The title's ray tracing off for now** (the user's decision, 2026-12-02;
  `ARCLAB_RAY_TRACING=1` turns it on). The structure builder's programs are the ones with a
  spilled user-data table (`arclab_shader::spill`); their dispatches are left out, no structure
  is built and every ray misses. Its stages feed each other through memory: one left out (its
  pipeline still being made) has the next write from garbage into title memory. Run scene14
  (builder on, pipelines by workers): the scene ran 34 s at 0.4 to 7 fps, then the title read a
  pointer that was a bit pattern (title+0x4e9b54a). VIctory-xmem and foxhound run with the
  builder off too.
- With scripted keys (`VICTORY_KEYS`), build with the `arclab-services/diagnostics` feature;
  without it the title sits on its start screen (runs scene9, scene10).

**Where it stops now** (ray tracing off; `stall.rs` logs a B580 queue with work left that has
not moved for 3 s, and the waits ArcLab put on it):

- Run scene15 (waits held on the card): the scene began at 25 fps; 2 s later two compute
  queues stood at mark 14, one held for the other's mark 16, the other with no wait and its
  lists not begun (DRED: none of them had started); the card was removed as hung 13 s later
  (no page fault: DRED's fault address was 0).
- Run scene16 (`ARCLAB_HOLD_WAITS=0`): no such stop. The scene ran 46 s at 0.4 to 2.8 fps, with
  510 to 585 pipelines waiting to be made and up to 10 s of waiting for them in a frame
  (summed over the title's threads). Then the direct queue stood at mark 6350 of 6363 for 24 s
  with no wait of ArcLab's on it and no removal, and the title stopped itself. The title's
  submitting thread was in `List::wait_for_last_run` (title+0x24821e3, `ExecuteCommandListsX`):
  the title submitted again a list whose earlier submission the card had not run, and ArcLab
  held the thread until it had; what that submission waited behind needs work the title submits
  later from the same thread. The console runs a list submitted again after its earlier run in
  the queue's order; the PC's runtime refuses a list still running.

So the next step is a submission thread per queue: the title's submissions, signals and waits
go in its order; the thread waits on the processor for a list's earlier run and for the marks
whose writes a list waits for, then submits, and the title's thread never waits there.

First part, written (not yet measured): a submission of a new recording takes the title list's
B580 list and leaves it a fresh closed one for its next reset (`List::take_for_run`, the VIctory
projects' `detach`); a list submitted again without a reset runs its last B580 list again after
its earlier run, and is counted in the log. Run scene17 had this without marking a reset as a
new recording (a mistake, fixed since): every later submission ran a list's first recording
again, the direct queue stood from 2 s on, and the card was removed 21.7 s in.

What the VIctory projects found about these waits (their `queue.rs`): the title's lists are
chains of jobs with waits in the middle (a compute list of 433 commands with 13 waits; graphics
lists of 341 dispatches, a wait, then draws), each for a value another queue's list writes in
the middle of its own chain. They cut a list at each wait into host lists of its own, and a
queue holds, on the processor and in order, the parts whose waits are not met; a present runs
what is still held.

## Next

1. A submission thread per queue (above); the pipelines the title used in earlier runs made
   while it loads (500 and more waited to be made in the first scene); the first scene's frame
   rate; then upscaling with XeSS on the B580 in place of the title's FSR 4 (its five
   `amd_fidelityfx_loader_xbox.dll` functions answered by ArcLab); `DispatchMesh` and indirect
   mesh dispatches; copies to and from buffer footprints; then the 65,536 draws left out because
   their memory is a block under 64 KiB.
2. The intro video stutters: the texture checks (above), not Bink; next, the video's frames
   brought up when Bink has decoded them (its frame buffers are registered with it).
3. Text missing letters (a texture filled bit by bit, its changes outside the checked samples:
   `ARCLAB_UPLOAD_HASH=whole` to confirm), and the textures refused for their flags.
4. Sound: it plays since the audio engine runs, but crackles; the XMA decoder's passes and voices
   (debug log) measured first; then the console's SHAPE mixing.
5. Geometry shaders in the translator, for the 195 `GS_VoxelizeGeneric_*` containers.
6. What the per-frame stream waits for, so that its stopgap goes; device methods 0x1c8 and
   0x218 (336 pipelines at start-up the VIctory projects never made).
7. Ray tracing, off for now (above): the title's ray tests run translated (the console's BVH
   walked in the shader); milestone 7 converts them for Xe2, the B580's ray-tracing units, with
   the builder's stages run all or none.
