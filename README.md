# ArcLab

ArcLab is an Xbox Series compatibility layer for Windows, built from the start for the
**Intel Arc B580** and for **low-end PCs**: one mid-range graphics card, an ordinary
8-core processor, 32 GB of memory.

It runs a title's own Xbox Series build on the PC: it loads the executable, provides the
system services it asks for, and translates its graphics work (Direct3D 12 for Xbox and
the console GPU's shader code) to the PC's Direct3D 12.

> **Status: milestone 2 (start).** ArcLab runs the title's start-up under its own control:
> its memory, threads, game runtime, input and DirectStorage work, it opens its archives
> and its window, and it stops where it creates its graphics device, milestone 3's
> subject. See [docs/roadmap.md](docs/roadmap.md) and [docs/m2-start.md](docs/m2-start.md).

## Why another layer

Other layers were built and tuned on high-end NVIDIA and AMD cards with fast processors.
On a B580 with an ordinary processor they spend most of each frame waiting: the card is
busy about half the time while the processor prepares and copies the next piece of work.
ArcLab makes the choices that are hard to change later with that machine in mind:

- **No copies of title memory every frame.** Title memory the GPU reads lives in card
  memory the processor writes directly (Resizable BAR).
- **No mesh-shader path on Arc** for the title's vertex shaders that it wraps as mesh
  programs: they run as ordinary vertex shaders.
- **32-lane waves** as the base of shader translation.
- **Two frames in flight** from the start.

The measurements behind each choice are in [docs/architecture.md](docs/architecture.md)
and [docs/target-machine.md](docs/target-machine.md).

## Build

Requirements: Windows 10 or 11, the Rust toolchain (`rust-toolchain.toml` pins it).

```powershell
cargo build --release
cargo test --workspace
```

## Use

You need your own dump of the title. ArcLab contains no game files and never will.

```powershell
.\launcher\arclab.ps1 inspect -Game 'D:\Games\Title\game_scarlett_master.exe'
.\launcher\arclab.ps1 run -Game 'D:\Games\Title\game_scarlett_master.exe' -Seconds 20
```

`inspect` lists what the title needs from the system; `run` loads it and runs its start-up
code under ArcLab's control, then reports its first calls (see
[docs/m1-load.md](docs/m1-load.md)). Or directly:

```powershell
.\target\release\arclab.exe inspect 'D:\Games\Title\game_scarlett_master.exe' --functions
```

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first: everything is
in English, every change that affects behaviour comes with a measurement, and no game
files, dumps or captures go into the repository.

## License and credits

ArcLab is free software under the GNU General Public License, version 3 or later
([LICENSE](LICENSE)). It builds on what the VIctory projects learned about the console
and the title; see [CREDITS.md](CREDITS.md).
