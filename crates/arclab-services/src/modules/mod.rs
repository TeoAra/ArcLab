// Ported from the VIctory projects: victory-hle/src/modules/mod.rs (GPL-3.0-or-later). See
// CREDITS.md. ArcLab's selection: the game runtime and what it stands on, nothing that
// needs the graphics side yet.

//! The console services, one module per area of the console API.
//!
//! Adding an API: write an `extern "system"` function named exactly like the import, then
//! list it with `hle_export!` in the module's `module()`.

pub mod apu;
pub mod audio;
pub mod display;
pub mod dsp;
pub mod dstorage;
pub mod files;
pub mod gameinput;
pub mod kernel;
pub mod lifecycle;
pub mod net;
pub mod rpcrt4;
pub mod speech;
pub mod storage;
pub mod xasync;
pub mod xg;
pub mod xgame;
pub mod xgameruntime;
pub mod xgamesave;
pub mod xgameui;
pub mod xmem;
pub mod xnetworking;
pub mod xpackage;
pub mod xstore;
pub mod xsystem;
pub mod xuser;

use crate::HleModule;

pub(crate) fn all() -> Vec<HleModule> {
    vec![
        kernel::module(),
        xgameruntime::module(),
        files::module(),
        lifecycle::module(),
        xsystem::module(),
        gameinput::module(),
        rpcrt4::module(),
        dstorage::module(),
        xg::module(),
        audio::module(),
        apu::module(),
        dsp::module(),
        net::module(),
    ]
}
