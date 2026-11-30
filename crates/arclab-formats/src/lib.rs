//! Data formats of the console's own: pure, bytes in and bytes out, no I/O.
//!
//! [`texture`]: the console GPU's tiled texture layouts (sizes, alignments, where each mip
//! and array slice starts, the address of each element, copies between tiled memory and
//! linear rows); [`xma`]: XMA2, the console's hardware audio codec. Ported from the VIctory
//! projects (see CREDITS.md).

pub mod texture;
pub mod xma;
