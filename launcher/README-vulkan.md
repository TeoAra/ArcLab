# ArcLab VI for the Intel Arc B580

The Windows launcher uses the Series S profile tested with VIctory Arc B580
Vulkan v2.3. Put the launcher next to that build's `victory.exe`, `d3d12.dll`,
`d3d12core.dll` and `dxgi.dll` in a dedicated directory. Select the local
title executable in the launcher.

- **Gioca** opens the game using its existing caches.
- **Precompila e gioca** translates the shader archive, executable and adjacent
  DLLs, then warms up to 400 pending pipelines requested by earlier gameplay.
  Measured slow pipelines in that history come first. It opens the game
  after the shader pass and one pipeline batch.
- **Precompila tutto il catalogo pipeline** changes **Precompila e gioca** to
  attempt every pending pipeline in the local catalog. It also inventories the
  title's RPF files recursively and passes archives up to 2 GiB to the shader
  scanner. Check `archivi.log` for the supplied and oversized archives.
  The current scanner reads files whole and recognizes exposed DXBC and SGD5
  records, so this pass cannot establish shader coverage inside other archive
  formats. The catalog count measures pipeline configurations.
  The stable profile prepares up to 400 configurations per batch with up to
  16 isolated compiler processes at normal Windows priority. Each process writes a separate cache and
  log. At the end of the batch, the launcher merges compatible Vulkan cache
  records before updating the journal. **Gioca dopo il lotto** starts the
  game at that point. A later full preparation resumes from the journal.
  The full queue schedules previously used configurations first and groups
  the rest by identical shader stages and hashes. Variants from the same
  family go to the same worker where possible. The launcher still attempts
  each pipeline configuration individually and logs the shader combinations
  in each batch.
  The experimental geometry profile and custom cache configurations use
  the original single-process path.
- **Apri log** opens the session directory under `%LOCALAPPDATA%\ArcLab\vulkan-logs`.
  The runtime also writes its own game log under `%LOCALAPPDATA%\victory\logs`.
- **Log I/O DirectStorage** records individual requests, timings and results
  from VIctory's Xbox DirectStorage compatibility layer in `directstorage.tsv`
  during gameplay.

Build the Windows launcher from the repository root in PowerShell.

```powershell
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $compiler /nologo /target:winexe /platform:x64 /optimize+ '/out:ArcLab VI Vulkan.exe' /reference:System.Drawing.dll /reference:System.Windows.Forms.dll /reference:System.Management.dll launcher\ArcLabVulkan.cs launcher\ParallelVulkanWarm.cs
```

In the recorded B580 run, 25,758 shaders were available in the cache and 227
were refused by translation. The runtime catalogued 93,790 pipeline
configurations with 15,103 shader combinations, and all 41 initially
selected previously used pipelines prepared in advance. Some mesh pipelines
still fail at game time. Their pixel shaders
require 64-bit typed atomics, which this VKD3D configuration does not expose
on the test machine. Shader preparation and this backend restriction have
separate effects.

The [pipeline usage patch](patches/victory-v2.3-pipeline-usage.patch) keeps
`early-pipelines.txt` current on Vulkan systems where VIctory has no
D3D12 pipeline library. The launcher caps the patched runtime's automatic
startup queue at 400 previously requested pipelines. Draw-time requests
remain available. Apply this patch to the VIctory v2.3 source tree before
building the stable `victory.exe`. The full catalog is an offline preparation
workload with the current runtime and driver. See the [B580 measurements](../README.md#shader-and-pipeline-measurements).

## Voxelization experiment

The launcher defaults to **Vulkan stabile**. If `victory-geometry.exe` is
present, the profile selector also offers **Voxelizzazione sperimentale**,
which launches the alternate runtime and uses its own Vulkan pipeline cache
directory. Each phase log records the selected profile and executable.

On the B580, the experimental run showed the HUD over a black scene at
1.7–1.8 FPS. After switching back to the stable profile, the save rendered the
world again, with 6.7 FPS during scene loading and a 15.2 FPS gameplay sample.
These are individual readings under different scene loads.

To build the alternate executable, check out VIctory-NVIDIA
`64d4931b3dd90305134512b805fc98f04119fb6e` and apply the cumulative
`arc-fixes-v2.2.patch` and incremental `arc-fixes-v2.3.patch` from the
[B580 releases](https://github.com/dengarIicdk/victory-arc-b580/releases).
Then apply [the ArcLab geometry patch](patches/victory-v2.3-voxelization.patch)
at that source tree's root and run
`cargo build --release --locked -p victory --features xess`.
Place the result next to the launcher as `victory-geometry.exe`.

The patch adapts ArcLab's Wave32 geometry translation (original
[VIctory-NVIDIA geometry work](https://git.gtahub.st/github/trustno1-coder--VIctory-NVIDIA/pulls/2801)).
All 195 unique `GS_VoxelizeGeneric_*` shaders in the local archive passed
offline DXIL validation. The experimental run did not confirm correct
in-game rendering.
These geometry shaders are separate from the mesh pipelines whose pixel
shaders require unavailable 64-bit typed atomics.

For the archive check, set `VICTORY_GEOMETRY_ARCHIVE` to the local
`shaders.rpf` and `VICTORY_DXIL` to the Microsoft validator DLL. Run
`cargo test --release --locked -p victory --features xess --bin victory voxelization_geometry_archive_on_wave32 -- --ignored --nocapture`.
