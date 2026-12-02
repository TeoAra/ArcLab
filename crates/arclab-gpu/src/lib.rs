//! ArcLab's graphics side, written for the Intel Arc B580 (milestone 3).
//!
//! The title draws through the console's Direct3D 12 (`d3d12_xs.dll`): a device, its
//! queues, command lists, resources in its own memory, descriptors and pipelines of the
//! console GPU's shader code. ArcLab serves that interface on the PC's Direct3D 12, with the
//! choices of `docs/architecture.md` from the start: the B580 first, title memory the card
//! reads without per-frame copies where it can, 32-lane waves, no mesh-shader path for the
//! title's vertex shaders wrapped as mesh programs, two frames in flight.
//!
//! It is built the way milestones 1 and 2 were: every console method ArcLab has not written
//! logs itself and fails, so each run of the title says what to write next. The console's
//! object layouts and method slots are taken from the VIctory projects' notes; the code is
//! ArcLab's own.

pub mod adapter;
pub mod allocator;
pub mod compose;
pub mod descriptor;
pub mod device;
pub mod dxgi;
pub mod fence;
pub mod frame;
pub mod heap;
mod inplace;
pub mod list;
pub mod mirror;
mod names;
pub mod object;
pub mod pipeline;
pub mod present;
pub mod query;
pub mod queue;
pub mod resource;
pub mod root;
mod stall;
pub mod texture;
mod threads;
pub mod translate;
pub mod upload;
pub mod watch;

/// The address of ArcLab's function for `function` of `module` (lower case, with `.dll`),
/// if the graphics side serves it.
pub fn provided(module: &str, function: &str) -> Option<usize> {
    match (module, function) {
        ("d3d12_xs.dll", "D3D12XboxCreateDevice") => Some(device::create as *const () as usize),
        ("d3d12_xs.dll", "D3D12SerializeVersionedRootSignature") => {
            Some(root::serialize_versioned as *const () as usize)
        }
        ("d3d12_xs.dll", "D3D12SerializeRootSignature") => Some(root::serialize as *const () as usize),
        _ => None,
    }
}
