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

## Specifications

- Microsoft's PE/COFF specification (`crates/arclab-image`).
