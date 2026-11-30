# Credits

ArcLab is a new codebase, but it stands on what other people learned first.

## The VIctory projects

The VIctory family of Xbox Series compatibility layers worked out how the console's
system services, graphics API, memory and shader code behave, and how the title uses
them. Their code and documentation are ArcLab's main reference:

- **VIctory** by Marvisak, the original layer.
- **VIctory-Belobug-AMD** by Belobug (beloooo), tuned for AMD Radeon.
- **victory-fork** by fxceless.
- **VIctory-NVIDIA** by trustno1-coder, tuned for NVIDIA RTX.
- **VIctory-ArcLab** by TeoAra, where the Intel Arc B580 measurements in
  `docs/target-machine.md` were first made.

…and every contributor in their histories. Where ArcLab brings in code from these
projects (all GPL-3.0-or-later), the commit and this file name the source.

## Code ported from the VIctory projects

For milestone 2, ArcLab took the console services that do not depend on the graphics card
as they are, and rebuilds only the graphics side for the Arc B580. Each file says where it
comes from in its first line.

| ArcLab | VIctory source |
|---|---|
| `crates/arclab-services/src/modules/*.rs` (kernel, files, lifecycle, xgameruntime, xasync, xuser, xsystem, xgame, storage, xgamesave, xnetworking, xpackage, xstore, xgameui, speech, display, gameinput, rpcrt4, dstorage) | `victory-hle/src/modules/` |
| `crates/arclab-services/src/{registry,runtime,host}.rs` | `victory-hle/src/` |
| `crates/arclab-services/src/formats/bcpack.rs` and `bcpack-tables.bin` (the format's constants) | `victory-formats/src/` |

Techniques taken from the VIctory projects and written anew in ArcLab: redirecting the
title's loads of the TLS array to its own index, giving a loaded DLL an import table so that
Windows assigns its TLS, the layout of `D3D12ConfigureVirtualMemoryX`'s configuration, and
the meaning of the console's XMem flags.

## Specifications

- Microsoft's PE/COFF specification (`crates/arclab-image`).
