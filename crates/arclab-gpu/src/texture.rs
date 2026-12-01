//! The B580's side of the title's textures.
//!
//! A title texture is memory at an address with a description. Its B580 side is a texture in
//! the card's memory, made the first time a command needs one on the card (a clear, a render
//! target, a view a shader reads, a present) and kept by address and description: what the
//! title places at the same address with the same description is one texture to the card, as
//! it is one memory to the console.
//!
//! The title's own barriers name the console's layouts, which the B580's states do not
//! follow, so ArcLab moves textures itself, per command list: every list finds every texture
//! in the common state and leaves it there when it closes ([`States`]), so lists the title
//! records on several threads at once never disagree about a texture's state.
//!
//! Where the B580 does not render to the title's format, a stand-in with at least its range
//! and precision takes its place (the VIctory projects measured these: the title renders to
//! R9G9B9E5, which no PC card does, and to 16-bit colours some refuse). Depth textures shaders
//! may read are made typeless, as Direct3D 12 needs for both depth and shader views.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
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
    /// The B580's format: the title's, its stand-in, or the typeless form of a depth format.
    pub format: DXGI_FORMAT,
    /// A depth texture's depth format (its views').
    pub depth: Option<DXGI_FORMAT>,
    /// Made to be written as unordered access.
    pub unordered: bool,
    pub width: u64,
    pub height: u32,
    pub dimension: u32,
    pub array: u16,
}

impl HostTexture {
    /// A texture of ArcLab's own (a back buffer) as one, for code that takes title textures.
    pub(crate) fn borrowed(
        texture: ID3D12Resource,
        format: DXGI_FORMAT,
        width: u64,
        height: u32,
    ) -> HostTexture {
        HostTexture {
            texture,
            format,
            depth: None,
            unordered: false,
            width,
            height,
            dimension: 3,
            array: 1,
        }
    }
}

// SAFETY: D3D12 resources are free-threaded.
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

/// A depth format's typeless form, which both depth and shader views take.
fn typeless_depth(format: u32) -> Option<u32> {
    match format {
        40 => Some(39),
        20 => Some(19),
        45 => Some(44),
        55 => Some(53),
        _ => None,
    }
}

/// The format a shader view of a texture of `format` takes when its description names none
/// or names a depth format: typed forms of typeless and depth formats.
pub fn view_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    let f = match format.0 {
        1 => 2,
        5 => 6,
        9 => 10,
        15 => 16,
        19 | 20 => 21,
        23 => 24,
        27 => 28,
        33 => 34,
        39 | 40 => 41,
        44 | 45 => 46,
        48 => 49,
        53 | 55 => 56,
        60 => 61,
        70 => 71,
        73 => 74,
        76 => 77,
        79 => 80,
        82 => 83,
        90 => 87,
        92 => 88,
        94 => 95,
        97 => 98,
        other => other,
    };
    DXGI_FORMAT(f)
}

/// The format the B580 renders and writes `format` in: the title's where the card both renders
/// to it and writes it as unordered access, else its stand-in. Pipelines name the same format
/// as the textures they draw into.
pub(crate) fn target_format(format: u32) -> u32 {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_DATA_FORMAT_SUPPORT, D3D12_FEATURE_FORMAT_SUPPORT, D3D12_FORMAT_SUPPORT1_RENDER_TARGET,
        D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW,
    };
    let Some(stand) = stand_in(format) else {
        return format;
    };
    static CHECKED: LazyLock<Mutex<HashMap<u32, bool>>> = LazyLock::new(Default::default);
    let mut checked = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
    let supported = *checked.entry(format).or_insert_with(|| {
        let Ok(card) = adapter::host() else {
            return false;
        };
        let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: DXGI_FORMAT(format as i32),
            ..Default::default()
        };
        // SAFETY: a plain query into our own structure.
        let asked = unsafe {
            card.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                size_of_val(&support) as u32,
            )
        };
        let needed =
            D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0;
        let ok = asked.is_ok() && support.Support1.0 & needed == needed;
        tracing::info!(
            format,
            stand_in = stand,
            renders = ok,
            "a title render format checked on the B580"
        );
        ok
    });
    if supported { format } else { stand }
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
    let title_format = crate::pipeline::pc_format(desc.format);
    // The PC's flags of the title's: render target, depth, unordered access (and no shader
    // reads with depth, where the title asks).
    let flags = desc.flags & 0x7
        | if desc.flags & 0x2 != 0 {
            desc.flags & 0x8
        } else {
            0
        };
    let depth = (flags & 0x2 != 0).then_some(title_format);
    // Depth textures shaders may read are typeless; textures the card renders to or writes
    // take the format pipelines name for them.
    let first = match depth.and_then(typeless_depth) {
        Some(t) if flags & 0x8 == 0 => t,
        _ if flags & 0x5 != 0 => target_format(title_format),
        _ => title_format,
    };
    // Colour textures are shared between the uses shaders make of them without transitions
    // (simultaneous access): translated shaders pick textures by index, so ArcLab cannot know
    // which a draw reads or writes.
    let flags = if depth.is_none() && desc.sample_count <= 1 {
        flags | 0x20
    } else {
        flags
    };
    let mut tries = vec![(first, flags)];
    if let Some(s) = stand_in(title_format).filter(|&s| s != first) {
        tries.push((s, flags));
    }
    if flags & 0x4 != 0 {
        tries.push((first, flags & !0x4));
    }
    if flags & 0x20 != 0 {
        tries.push((first, flags & !0x20));
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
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
                if format != title_format || flags != (desc.flags & 0xf) {
                    tracing::debug!(
                        title_format,
                        format,
                        flags = format_args!("{flags:#x}"),
                        width = desc.width,
                        height = desc.height,
                        "a B580 texture in another format or with other uses than the title's"
                    );
                }
                return Some(HostTexture {
                    texture,
                    format: DXGI_FORMAT(format as i32),
                    depth: depth.map(|d| DXGI_FORMAT(d as i32)),
                    unordered: flags & 0x4 != 0,
                    width: desc.width,
                    height: desc.height,
                    dimension: desc.dimension,
                    array: desc.depth_or_array_size,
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

/// The states one command list has moved textures to, away from the common state every list
/// starts and ends with.
#[derive(Default)]
pub struct States {
    held: HashMap<usize, (Arc<HostTexture>, D3D12_RESOURCE_STATES)>,
}

impl States {
    /// Records into `list` the move of `texture` to `state`.
    pub fn to(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        texture: &Arc<HostTexture>,
        state: D3D12_RESOURCE_STATES,
    ) {
        let key = Arc::as_ptr(texture) as usize;
        let before = self
            .held
            .get(&key)
            .map_or(D3D12_RESOURCE_STATE_COMMON, |(_, s)| *s);
        if before == state {
            return;
        }
        // SAFETY: a plain D3D12 call with a valid barrier.
        unsafe { list.ResourceBarrier(&[transition(&texture.texture, before, state)]) };
        if state == D3D12_RESOURCE_STATE_COMMON {
            self.held.remove(&key);
        } else {
            self.held.insert(key, (texture.clone(), state));
        }
    }

    /// The state this list last left `texture` in.
    pub fn of(&self, texture: &Arc<HostTexture>) -> D3D12_RESOURCE_STATES {
        self.held
            .get(&(Arc::as_ptr(texture) as usize))
            .map_or(D3D12_RESOURCE_STATE_COMMON, |(_, s)| *s)
    }

    /// Records into `list` the move of every texture back to the common state.
    pub fn back(&mut self, list: &ID3D12GraphicsCommandList) {
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = self
            .held
            .values()
            .map(|(t, s)| transition(&t.texture, *s, D3D12_RESOURCE_STATE_COMMON))
            .collect();
        if !barriers.is_empty() {
            // SAFETY: a plain D3D12 call with valid barriers; the textures are held until then.
            unsafe { list.ResourceBarrier(&barriers) };
        }
        self.held.clear();
    }

    /// Forgets every state (a list reset: its earlier recording is gone).
    pub fn forget(&mut self) {
        self.held.clear();
    }
}
