# The target machine

ArcLab is designed for one machine first and measured on it. Everything here was measured
between 2026-11-28 and 2026-11-30, with VIctory-ArcLab (the reference layer, which runs the
title today) or with GPU tests, unless it says otherwise.

## Hardware and driver

| | |
|---|---|
| Graphics | Intel Arc B580, 12 GB (12,118 MB reported to Direct3D 12) |
| Driver | 32.0.101.9175, Windows `TdrDelay` raised to 10 s |
| Processor | 8 cores, 16 threads, 2.6 GHz |
| Memory | 32 GB |

## What the B580 does and does not do

- **Resizable BAR is available.** `D3D12_FEATURE_D3D12_OPTIONS16.GPUUploadHeapSupported`
  is true: buffers can live in card memory and be written by the processor directly
  (`D3D12_HEAP_TYPE_GPU_UPLOAD`). Reads by the processor from such memory are slow; it is
  for data the processor writes and the card reads.
- **32-lane waves.** Pipelines that require 64-lane waves (`WaveSize(64)`) are refused.
  The console runs most programs on 64-lane waves, so translation must not depend on it.
- **View heaps of at most about one million views.** A heap of 2^22 views cannot be made;
  1,000,000 can.
- **Raw buffer accesses through typed views are bounded by the element count taken as
  bytes.** A raw access through an `R32` typed view of N elements reaches only the first N
  bytes, a quarter of the buffer (reproduced in a GPU test; the left-quarter lighting strip
  in the reference layer). Raw accesses through typed `R32` views must be typed accesses.
- **Copies into `R9G9B9E5_SHAREDEXP` textures stop the card** (11-13 s, device removal).
  Such textures need another form (for example a float texture a shader decodes).
- **Mesh draws can fault inside the driver.** Indirect mesh draws end in device removal
  with a page fault at `0xffff8000_xxxx_xxxx`, outside every allocation an application gets
  (all committed buffers and heaps land at `0xffffb802_xxxx_xxxx`, 64 KiB to 512 MiB). It
  happens only when the draws rasterise: with each mesh draw cut to one pixel, no fault in
  481 s and 203 s. The programs involved are the title's vertex shaders wrapped as mesh
  programs: 128 threads, 128 vertices, 128 primitives, one vertex and one primitive a lane,
  no per-primitive outputs, no shared memory, 3.5-15.9 KiB of outputs (under the 32 KiB
  limit). In the reference layer it now ends runs 12-30 s into the prison scene.

## Where a frame goes (reference layer)

Prison cell scene, 1920x1080 output, 1280x720 internal, no ray tracing:

| | |
|---|---|
| Frame | 360-440 ms (2.3-2.8 fps) |
| Processor preparing a submission | 85-116 ms, of which 25-33 ms copying about 120 MB to the card |
| Copying results back | about 85 ms for about 43 MB |
| Card busy, by its own clock | 46-57 % of the frame |

The card waits for the processor most of the frame. Lowering what the card renders does
not shorten it; removing copies and preparing the next frame while the card works does.

With the title's ray-tracing structure builder running, the card's time per frame went
from about 220 ms to about 530 ms in the same scene.

## The title, as `arclab inspect` reads it

`game_scarlett_master.exe`, linked 2026-11-13: 120.2 MB file, 185.0 MB mapped at
`0x140000000`, 10 sections, entry point in `.text`. It imports **587 functions from 68
modules**: Windows API sets (`api-ms-win-core-*`, the C runtime), the C++ runtime
(`msvcp140`, 113 functions), networking (`ws2_32`, `winhttp`, `libhttpclient.gdk`), media
(`mfplat`, `bink2scarlett`), and the console's own modules (`d3d12_xs`, `xg_xs`, `xmem`,
`xapu`, `acphal`, `xboxbvhbuilder`, `chad`, `xcrdapi`, `gameinput`,
`amd_fidelityfx_loader_xbox`). It has 598,282 base relocations and two TLS callbacks. That
list is the system surface ArcLab has to provide.
