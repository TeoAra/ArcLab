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
| `crates/arclab-services/src/modules/xg.rs` (`xg_xs.dll`, the console's texture layout library) | `victory-hle/src/modules/xg.rs` |
| `crates/arclab-formats/src/texture.rs` (the console GPU's texture layouts, after AMD's addrlib, whose MIT notice it keeps) | `victory-formats/src/texture.rs` |
| `crates/arclab-shader/src/` (the console shader translator) | `victory-shader/src/` |
| `crates/arclab-services/src/modules/{audio,apu,dsp,net}.rs` (the console's audio hardware `AcpHal.dll`, `xapu.dll`, `chad.dll`; Winsock and WinHTTP as a console without a network cable) | `victory-hle/src/modules/` |
| `crates/arclab-formats/src/xma.rs` and `xma/tables.rs` (XMA2, after FFmpeg's `wmaprodec.c`, LGPL-2.1-or-later) | `victory-formats/src/` |

Techniques taken from the VIctory projects and written anew in ArcLab: redirecting the
title's loads of the TLS array to its own index, giving a loaded DLL an import table so that
Windows assigns its TLS, the layout of `D3D12ConfigureVirtualMemoryX`'s configuration, and
the meaning of the console's XMem flags.

For milestone 3, the graphics device in `crates/arclab-gpu` is ArcLab's own code; what it
takes from the VIctory projects' notes is knowledge of the console: its objects' layouts
and method slots (device, queue, list, fence, resource, descriptor heap), the arguments of
its own methods, its descriptor sizes, that the root signature serializer can be the PC's,
and the allocation attributes of committed resources' memory. The places where the title
applies its output size and checks its back buffers' pool, which ArcLab's loader patches for
Full HD (`crates/arclab-loader/src/output.rs`), come from the same notes. So do the layout of the
console queue's page mapping copies (`CopyPageMappingsBatchX`) and of the lists'
`CopyMemoryToMemoryX`, and the layout of the engine's SGD5 shader files
(`crates/arclab-shader/src/sgd5.rs`, read anew).

From the **victory-amd** fork (eikkapine/victory-amd, GPL-3.0): the way to play the title's Bink
videos to their end at once (`VICTORY_SKIP_INTRO` there, `ARCLAB_SKIP_INTRO` here, written anew in
`crates/arclab-loader/src/videos.rs`).

## Specifications

- Microsoft's PE/COFF specification (`crates/arclab-image`).
