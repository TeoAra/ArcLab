//! The B580's side of the title's textures.
//!
//! A title texture is memory at an address with a description. Its B580 side is a texture in
//! the card's memory, made the first time a command needs one on the card (a clear, a render
//! target, a present) and kept by address and description: what the title places at the same
//! address with the same description is one texture to the card, as it is one memory to the
//! console. ArcLab moves it to the state each use needs: the title's own barriers name the
//! console's layouts, which the B580's states do not follow.
//!
//! Where the B580 does not render to the title's format, a stand-in with at least its range
//! and precision takes its place (the VIctory projects measured these: the title renders to
//! R9G9B9E5, which no PC card does, and to 16-bit colours some refuse).

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION,
    D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12GraphicsCommandList,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

use crate::adapter;
use crate::resource::{BUFFER, ResourceDesc};

/// A title texture's B580 side.
pub struct HostTexture {
    pub texture: ID3D12Resource,
    /// The B580's format: the title's, or its stand-in.
    pub format: DXGI_FORMAT,
    pub width: u64,
    pub height: u32,
    /// The state the last recorded command left it in.
    state: AtomicU32,
}

// SAFETY: D3D12 resources are free-threaded; the state is atomic.
unsafe impl Send for HostTexture {}
// SAFETY: as above.
unsafe impl Sync for HostTexture {}

/// A title texture as the card's textures are kept: its address and description words.
type Key = (u64, [u32; 14]);

static TEXTURES: LazyLock<Mutex<HashMap<Key, Arc<HostTexture>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// What stands in for `format` where the B580 refuses to render to it or write it as
/// unordered access: R9G9B9E5 (67) → R16G16B16A16_FLOAT (10); B5G5R5A1 (86) and B4G4R4A4
/// (115) → R8G8B8A8_UNORM (28).
fn stand_in(format: u32) -> Option<u32> {
    match format {
        67 => Some(10),
        86 | 115 => Some(28),
        _ => None,
    }
}

/// The B580 texture of the title's texture at `address` described by `desc`, made on first
/// use. `None` for buffers, and for what the B580 makes no texture of (in the log).
pub fn of(address: u64, desc: &ResourceDesc) -> Option<Arc<HostTexture>> {
    if desc.dimension == BUFFER {
        return None;
    }
    let key = (address, desc.words());
    let mut textures = TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = textures.get(&key) {
        return Some(t.clone());
    }
    let made = Arc::new(make(desc)?);
    textures.insert(key, made.clone());
    Some(made)
}

/// The title's description as the PC's, with `format` and `flags`.
fn pc_desc(desc: &ResourceDesc, format: u32, flags: u32) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION(desc.dimension as i32),
        Alignment: 0,
        Width: desc.width,
        Height: desc.height,
        DepthOrArraySize: desc.depth_or_array_size,
        MipLevels: desc.mip_levels,
        Format: DXGI_FORMAT(format as i32),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: desc.sample_count.max(1),
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAGS(flags as i32),
    }
}

/// Makes the B580 texture: the title's format and uses (render target, depth, unordered
/// access) first; then the format's stand-in; then without unordered access.
fn make(desc: &ResourceDesc) -> Option<HostTexture> {
    let card = adapter::host().ok()?;
    // The PC's flags of the title's: render target, depth, unordered access (and no shader
    // reads with depth, where the title asks).
    let flags = desc.flags & 0x7
        | if desc.flags & 0x2 != 0 {
            desc.flags & 0x8
        } else {
            0
        };
    let mut tries = vec![(desc.format, flags)];
    if let Some(s) = stand_in(desc.format) {
        tries.push((s, flags));
    }
    if flags & 0x4 != 0 {
        tries.push((desc.format, flags & !0x4));
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let wanted = (desc.format, flags);
    for (format, flags) in tries {
        let pc = pc_desc(desc, format, flags);
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a plain D3D12 call with valid descriptions.
        let asked = unsafe {
            card.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &pc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
        };
        match (asked, made) {
            (Ok(()), Some(texture)) => {
                if (format, flags) != wanted {
                    tracing::info!(
                        title_format = desc.format,
                        format,
                        flags = format_args!("{flags:#x}"),
                        width = desc.width,
                        height = desc.height,
                        "a B580 texture with a stand-in"
                    );
                }
                return Some(HostTexture {
                    texture,
                    format: DXGI_FORMAT(format as i32),
                    width: desc.width,
                    height: desc.height,
                    state: AtomicU32::new(D3D12_RESOURCE_STATE_COMMON.0 as u32),
                });
            }
            (Err(e), _) => tracing::debug!(format, flags, error = %e, "the B580 made no texture this way"),
            (Ok(()), None) => {}
        }
    }
    tracing::warn!(?desc, "the B580 made no texture for a title texture");
    None
}

/// A transition barrier of all of `texture` from `before` to `after`, borrowing it (no count
/// taken, none given back).
pub fn transition(
    texture: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: the same interface pointer, borrowed for the barrier's call; the
                // ManuallyDrop keeps it from being released.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

impl HostTexture {
    /// Records into `list` the move to `state`, from the state the last recorded use left.
    pub fn to_state(&self, list: &ID3D12GraphicsCommandList, state: D3D12_RESOURCE_STATES) {
        let before = self.state.swap(state.0 as u32, Ordering::AcqRel);
        if before != state.0 as u32 {
            let barrier = transition(&self.texture, D3D12_RESOURCE_STATES(before as i32), state);
            // SAFETY: a plain D3D12 call with a valid barrier.
            unsafe { list.ResourceBarrier(&[barrier]) };
        }
    }
}
