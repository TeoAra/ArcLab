# ArcLab

ArcLab is a Windows compatibility project for Xbox Series titles, developed on an Intel Arc B580. The repository contains ArcLab Native, an independent Rust runtime, and ArcLab VI, a Windows launcher for the VIctory Vulkan backend. Testing uses a local Xbox Series build of Grand Theft Auto VI. Game files and captures stay outside the repository.

## Current status

| Backend | B580 results |
| --- | --- |
| **ArcLab VI Vulkan, Series S** | Reached gameplay, with samples of 8.2 FPS outdoors and 15.2 FPS in a lighter scene. Dense scenery dipped as low as 3.5 FPS. Missing surfaces, triangular artifacts and texture streaming stalls remain. |
| **ArcLab Native, D3D12** | Reached the title screen and loaded into the opening scene. Rendering and audio are still incomplete. [Native graphics milestone](docs/m3-graphics.md) |

The Vulkan run used Windows 11, an Arc B580 with 12 GB of VRAM and driver 32.0.101.9175, an 8-core/16-thread CPU and 32 GB of RAM. The frame-rate samples come from different scenes and do not represent a sustained average.

## Start ArcLab VI Vulkan

1. Build the Windows launcher using the [Vulkan setup guide](launcher/README-vulkan.md). Place it next to the supported VIctory Vulkan build and its local graphics DLLs.
2. Select your local title executable and choose **Vulkan stabile**.
3. Choose **Gioca** to use the current cache, or **Precompila e gioca** to scan shaders and prepare up to 400 pending pipelines requested during earlier gameplay.
4. Enable **Precompila tutto il catalogo pipeline** for the full queue. The stable profile runs up to 16 compiler processes per batch. Choose **Gioca dopo il lotto** to start after the current batch is saved. The next full run resumes from the journal.

Use **Apri log** to open the session folder under `%LOCALAPPDATA%\ArcLab\vulkan-logs`. It contains shader translation, pipeline and per-process VKD3D logs. **Log I/O DirectStorage** adds `directstorage.tsv` during gameplay.

## Shader and pipeline measurements

The stable shader scan found **25,758 usable shaders** and **227 translation failures**. The runtime catalog contains **93,790 pipeline configurations** using **15,103 shader combinations**. Pipeline configurations include render state as well as shaders, so the two totals measure different work.

| B580 test | Elapsed | Cache result |
| --- | ---: | --- |
| 400 pipeline attempts, one process, game cache | 137 s | 395 host pipelines created |
| 640 attempts, 16 processes sharing one test cache | 57 s | 38 unique Vulkan records retained |
| 640 attempts, 16 isolated test caches | 96 s | 626 host pipelines created, 620 unique Vulkan records retained. VKD3D read the merged result. |
| 400 attempts, integrated batch runner, 16 isolated caches with a copied base cache | 29.4 s | 391 host pipelines created, 9 refused, 109 Vulkan records added to the existing cache |

The last measurement used an isolated copy of the cache and a previously exercised driver. A first run with an empty cache can take longer. None of these tests compiled the full catalog in five minutes. The measured timings should not be extrapolated to a cold catalog completion time without a complete run.

A gameplay replay with the [Vulkan pipeline usage patch](launcher/patches/victory-v2.3-pipeline-usage.patch) grew the saved draw and dispatch history from **41 to 1,640 configurations**. The fast path uses this history to prioritize one batch before play.

The next launch on the same isolated copy took **100 seconds** from archive inventory to the game launch log, including a **28-second shader pass** and a **67.7-second batch**. It attempted 400 observed configurations, created 396 host pipelines, recorded four refusals and added 57 Vulkan cache records.

The full queue groups configurations that share the same shader stages.
In two paired 400-configuration tests selected for shader reuse, colocating
those variants reduced batch time from **9.6–9.7 s to 4.5–4.8 s**. All 400
host pipelines were created in each test. These are selected samples and
the full catalog will include shader families with different costs.

The current scanner accepts RPF inputs up to 2 GiB and detects exposed DXBC and SGD5 records. Eight larger RPF9 archives remain outside this scan. Some mesh pipelines fail in VKD3D because their pixel shaders require 64-bit typed atomics. The experimental voxelization build translated 198 additional containers offline, but its gameplay test rendered the HUD over a black scene. The launcher defaults to the stable profile.

## Build and run ArcLab Native

Install the Rust toolchain pinned in `rust-toolchain.toml`, then run on Windows.

```powershell
cargo build --release
cargo test --workspace
.\launcher\arclab.ps1 inspect -Game 'D:\Games\Title\game_scarlett_master.exe'
.\launcher\arclab.ps1 run -Game 'D:\Games\Title\game_scarlett_master.exe' -Seconds 20
```

The Native runtime maps the console executable and implements Windows-side equivalents for the console's memory, file, input and graphics services. The Vulkan launcher is under [`launcher/`](launcher), and the Native CLI and Rust runtime are under [`apps/`](apps) and [`crates/`](crates). See the [architecture](docs/architecture.md), [roadmap](docs/roadmap.md) and [target-machine notes](docs/target-machine.md) for the Native design and measurements.

## Contributing and license

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the testing and asset rules. ArcLab is licensed under the [GNU GPL v3 or later](LICENSE). See [CREDITS.md](CREDITS.md) for upstream work and acknowledgments. The project is unaffiliated with Rockstar Games, Take-Two Interactive, Microsoft, Intel or AMD.
