//! Resources: buffers and textures in console memory.
//!
//! On the console, memory is one pool and a GPU address is the processor's address of the
//! same bytes. The title maps physical pages at addresses of its choosing and places
//! resources there (`CreateResourceAtAddress`, a device method of the newer interfaces), or
//! has the device allocate them (committed resources, its back buffers among them). Either
//! way a resource is a description of memory at an address, and the title sizes and places
//! its resources by the console's own layouts, which `arclab-formats` computes. ArcLab's
//! resources record the address and the description; where each one lives on the B580 and
//! how its bytes get there follow from what the title is measured to do with them
//! (`docs/m3-graphics.md`).

use std::sync::atomic::{AtomicU64, Ordering};

use arclab_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DESC1, ID3D12Resource,
    ID3D12Resource1, ID3D12Resource2,
};
use windows::core::Interface;

use crate::device;
use crate::heap::HeapProperties;
use crate::object::{
    self, E_INVALIDARG, E_OUTOFMEMORY, HRESULT, Iid, Object, PAGEABLE_IIDS, RESOURCE, Table, This, iid_of,
    missing_table,
};

const RESOURCE_IIDS: [Iid; 3] = [
    iid_of(ID3D12Resource::IID),
    iid_of(ID3D12Resource1::IID),
    iid_of(ID3D12Resource2::IID),
];

fn answers(iid: &Iid) -> bool {
    RESOURCE_IIDS.contains(iid) || PAGEABLE_IIDS.contains(iid)
}

/// `D3D12_RESOURCE_DESC`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == size_of::<D3D12_RESOURCE_DESC>());

/// `D3D12_RESOURCE_DESC1`: the same fields, then the sampler feedback mip region, all in
/// one structure (so 64 bytes, not 56 plus 12).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDesc1 {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub layout: u32,
    pub flags: u32,
    pub feedback_region: [u32; 3],
}
const _: () = assert!(size_of::<ResourceDesc1>() == size_of::<D3D12_RESOURCE_DESC1>());

impl ResourceDesc1 {
    pub fn base(&self) -> ResourceDesc {
        ResourceDesc {
            dimension: self.dimension,
            alignment: self.alignment,
            width: self.width,
            height: self.height,
            depth_or_array_size: self.depth_or_array_size,
            mip_levels: self.mip_levels,
            format: self.format,
            sample_count: self.sample_count,
            sample_quality: self.sample_quality,
            layout: self.layout,
            flags: self.flags,
        }
    }
}

/// `D3D12_RESOURCE_DIMENSION`s.
pub const BUFFER: u32 = 1;
pub const TEXTURE_1D: u32 = 2;
pub const TEXTURE_2D: u32 = 3;
pub const TEXTURE_3D: u32 = 4;
/// `D3D12_RESOURCE_FLAG`s the layout depends on.
const RENDER_TARGET: u32 = 0x1;
const DEPTH_STENCIL: u32 = 0x2;

const KIB_64: u64 = 64 << 10;

fn dimension_name(dimension: u32) -> &'static str {
    match dimension {
        BUFFER => "buffer",
        TEXTURE_1D => "1D texture",
        TEXTURE_2D => "2D texture",
        TEXTURE_3D => "3D texture",
        _ => "unknown",
    }
}

/// A texture's layout in console memory. The description's layout field is
/// `0x100 | swizzle mode`, 1 for linear, or 0 for the console's own pick: linear for 1D
/// textures, the 64 KiB depth and render target modes for those, else the 4 KiB standard
/// mode (the VIctory projects' notes: the title's streaming checks its textures' sizes
/// against these).
pub fn texture_layout(desc: &ResourceDesc) -> Option<Texture> {
    let dimension = match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        TEXTURE_2D => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match desc.layout {
        0 if dimension == Dimension::Tex1d => Swizzle::LINEAR,
        0 if desc.flags & DEPTH_STENCIL != 0 => Swizzle::SW_64KB_Z_X,
        0 if desc.flags & RENDER_TARGET != 0 => Swizzle::SW_64KB_R_X,
        0 => Swizzle::SW_4KB_S,
        1 => Swizzle::LINEAR,
        l if l & !0xff == 0x100 => Swizzle(l & 0xff),
        _ => return None,
    };
    Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array_size),
        mips: u32::from(desc.mip_levels),
        format: desc.format,
        samples: desc.sample_count.max(1),
        swizzle,
    })
    .ok()
}

/// `D3D12_RESOURCE_ALLOCATION_INFO`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocationInfo {
    pub size: u64,
    pub alignment: u64,
}

/// What a resource takes in console memory: a buffer its width, in 64 KiB; a texture its
/// console layout, at the layout's alignment or the description's if larger. `None` for
/// what the layouts do not know.
pub fn footprint(desc: &ResourceDesc) -> Option<AllocationInfo> {
    let (size, alignment) = if desc.dimension == BUFFER {
        (desc.width, desc.alignment.max(KIB_64))
    } else {
        let t = texture_layout(desc)?;
        (t.size, desc.alignment.max(t.alignment))
    };
    if size == 0 || !alignment.is_power_of_two() {
        return None;
    }
    Some(AllocationInfo {
        size: size.checked_next_multiple_of(alignment)?,
        alignment,
    })
}

/// `D3D12_RESOURCE_ALLOCATION_INFO1`: where one resource of a placement goes.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocationInfo1 {
    pub offset: u64,
    pub alignment: u64,
    pub size: u64,
}

/// Resources placed one after another: their whole footprint, telling `each` where every
/// one goes. A resource with no console size makes the whole `u64::MAX`, as the PC
/// documents, and its own entry `u64::MAX` too.
fn place(
    descs: impl Iterator<Item = ResourceDesc>,
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo {
        size: 0,
        alignment: KIB_64,
    };
    for (i, desc) in descs.enumerate() {
        let Some(one) = footprint(&desc) else {
            tracing::warn!(?desc, "no console size for a resource");
            each(
                i,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size: u64::MAX,
                },
            );
            return AllocationInfo {
                size: u64::MAX,
                alignment: 0,
            };
        };
        let offset = total.size.next_multiple_of(one.alignment);
        each(
            i,
            AllocationInfo1 {
                offset,
                alignment: one.alignment,
                size: one.size,
            },
        );
        total.size = offset + one.size;
        total.alignment = total.alignment.max(one.alignment);
    }
    total
}

/// The console's device method 0x360, `GetResourceAllocationInfo2(visible nodes, count,
/// descs1, each)`: [`allocation_info`] for the newer descriptions, also telling where each
/// resource goes. Its 16-byte result comes back through a pointer the title passes first.
/// The title asserts that the size it gets is under 4 GiB (title+0xabfe15).
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn allocation_info2(
    out: *mut AllocationInfo,
    _device: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        // SAFETY: the title passes `count` descriptions.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    let info = place(descs.iter().map(ResourceDesc1::base), |i, one| {
        if !each.is_null() {
            // SAFETY: the title's room for `count` entries.
            unsafe { each.add(i).write(one) };
        }
    });
    // SAFETY: the title's room for the result (null is tolerated).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = info;
    }
    out
}

/// Device method `GetResourceAllocationInfo(visible nodes, count, descs)`. Its 16-byte
/// result comes back through a pointer the title passes first (as its calls show).
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn allocation_info(
    out: *mut AllocationInfo,
    _device: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        // SAFETY: the title passes `count` descriptions.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    let info = place(descs.iter().copied(), |_, _| ());
    // SAFETY: the title's room for the result (null is tolerated).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = info;
    }
    out
}

/// A committed resource's memory, from the title's own allocator (`XMemAlloc`, which titles
/// hook to place graphics memory themselves: this title puts its back buffers in a block of
/// its own and checks that they fill it), zeroed as committed resources start.
struct Committed {
    at: usize,
    size: u64,
    attributes: u64,
}

impl Drop for Committed {
    fn drop(&mut self) {
        // Measured first: memory the card works on in place is about to go back to its
        // allocator, which may give its pages back to Windows under the card's heap.
        crate::inplace::note_freed(self.at as u64, self.size);
        // SAFETY: allocated by `XMemAlloc` with these attributes.
        unsafe { arclab_system::xmem::free(self.at, self.attributes) };
    }
}

/// The allocation attributes of a committed resource's memory: the graphics allocator's id
/// (128, bits 16-23), 2 MiB pages from 2 MiB up and 64 KiB pages below (bits 14-15), the
/// alignment's log2 (bits 24-28) and the memory type (bits 29-32: 1 for the default heap, 3
/// for the others). The console runtime's own choice is not known; these are the VIctory
/// projects', which the title's back buffer check accepts.
fn attributes(info: AllocationInfo, heap_kind: u32) -> u64 {
    const GRAPHICS_ALLOCATOR: u64 = 128 << 16;
    let pages: u64 = if info.size >= 2 << 20 { 2 } else { 1 };
    let memory: u64 = if heap_kind == crate::heap::DEFAULT { 1 } else { 3 };
    let alignment = u64::from(info.alignment.max(1).trailing_zeros());
    GRAPHICS_ALLOCATOR | pages << 14 | alignment << 24 | memory << 29
}

/// A console resource.
#[repr(C)]
pub struct Resource {
    object: Object,
    /// Where it is in console memory: its GPU address, as on the console.
    pub address: u64,
    pub desc: ResourceDesc,
    /// Its size in console memory.
    pub size: u64,
    /// The heap's properties and flags it was made with (committed resources).
    pub heap: Option<(HeapProperties, u32)>,
    /// The barrier layout, or the state, the title created it in.
    pub initial: u32,
    /// Memory ArcLab allocated for it (committed resources).
    committed: Option<Committed>,
}

fn resource<'a>(this: This) -> &'a Resource {
    // SAFETY: called from resource methods only, with a resource.
    unsafe { &*this.cast::<Resource>() }
}

/// The resource `this` is, if it is not null: the title passes its resources where
/// resources go.
pub(crate) fn of<'a>(this: This) -> Option<&'a Resource> {
    // SAFETY: as above; null is no resource.
    unsafe { this.cast::<Resource>().as_ref() }
}

impl ResourceDesc {
    /// The description as the words the console's placed views pass it in.
    pub fn words(&self) -> [u32; 14] {
        // SAFETY: a plain 56-byte structure, read as words.
        unsafe { std::mem::transmute_copy(self) }
    }
}

/// How many resources the log describes one by one (later ones at the debug level).
const DESCRIBED: u64 = 96;

fn describe(how: &'static str, address: u64, desc: &ResourceDesc, size: u64, initial: u32, heap_flags: u32) {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let n = MADE.fetch_add(1, Ordering::Relaxed);
    if n < DESCRIBED {
        tracing::info!(
            n,
            how,
            address = format_args!("{address:#x}"),
            kind = dimension_name(desc.dimension),
            width = desc.width,
            height = desc.height,
            depth_or_array = desc.depth_or_array_size,
            mips = desc.mip_levels,
            format = desc.format,
            samples = desc.sample_count,
            texture_layout = format_args!("{:#x}", desc.layout),
            flags = format_args!("{:#x}", desc.flags),
            bytes = size,
            initial = format_args!("{initial:#x}"),
            heap_flags = format_args!("{heap_flags:#x}"),
            "resource"
        );
    }
}

/// The console's device method `CreateResourceAtAddress(address, desc1, layout, clear value,
/// iid, out)` (0x428): a resource in memory the title mapped itself, created with enhanced
/// barriers' layouts (the VIctory projects' notes give its arguments).
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_at_address(
    _device: This,
    address: u64,
    desc: *const ResourceDesc1,
    layout: u32,
    _clear: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(desc) = (unsafe { desc.as_ref() }).map(ResourceDesc1::base) else {
        return E_INVALIDARG;
    };
    if address == 0 {
        return E_INVALIDARG;
    }
    let size = footprint(&desc).map_or(0, |f| f.size);
    describe("at an address", address, &desc, size, layout, 0);
    let resource = Box::new(Resource {
        object: Object::new(&FUNCTIONS),
        address,
        desc,
        size,
        heap: None,
        initial: layout,
        committed: None,
    });
    object::hand_out(RESOURCE, resource, iid, out, answers)
}

/// A committed resource: memory of its own, zeroed, at an address ArcLab picks.
fn committed(
    heap: &HeapProperties,
    heap_flags: u32,
    desc: ResourceDesc,
    initial: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(info) = footprint(&desc) else {
        tracing::warn!(?desc, "no console size for a committed resource");
        return E_INVALIDARG;
    };
    let attributes = attributes(info, heap.kind);
    // SAFETY: the title's allocator, for `size` bytes with these attributes.
    let at = unsafe { arclab_system::xmem::alloc(info.size as usize, attributes) };
    if at == 0 {
        return E_OUTOFMEMORY;
    }
    // SAFETY: the allocator handed out `size` bytes.
    unsafe { std::ptr::write_bytes(at as *mut u8, 0, info.size as usize) };
    describe("committed", at as u64, &desc, info.size, initial, heap_flags);
    let resource = Box::new(Resource {
        object: Object::new(&FUNCTIONS),
        address: at as u64,
        desc,
        size: info.size,
        heap: Some((*heap, heap_flags)),
        initial,
        committed: Some(Committed {
            at,
            size: info.size,
            attributes,
        }),
    });
    object::hand_out(RESOURCE, resource, iid, out, answers)
}

/// Device method `CreateCommittedResource(heap, heap flags, desc, state, clear value, iid,
/// out)`, and the console's `CreateCommittedResourceX` (0x260), whose description is the PC's
/// followed by DCC options ArcLab has no use for (the VIctory projects' notes: AMD's upscaler
/// makes its resources this way on Series S, and throws when it fails).
///
/// # Safety
/// Called by title code with its own pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn create_committed(
    _device: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    state: u32,
    _clear: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's descriptions (null is refused).
    let (Some(heap), Some(&desc)) = (unsafe { (heap.as_ref(), desc.as_ref()) }) else {
        return E_INVALIDARG;
    };
    committed(heap, heap_flags, desc, state, iid, out)
}

/// The console's device method 0x3f8, `CreateCommittedResource3`'s arguments: `(heap, heap
/// flags, desc1, layout, clear value, protected session, castable format count, castable
/// formats, iid, out)` (the VIctory projects' notes: the title's back buffers come this way,
/// with the heap flag that allows display).
///
/// # Safety
/// Called by title code with its own pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn create_committed3(
    _device: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    layout: u32,
    _clear: *const u8,
    _protected: This,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's descriptions (null is refused).
    let (Some(heap), Some(desc)) = (unsafe { (heap.as_ref(), desc.as_ref()) }) else {
        return E_INVALIDARG;
    };
    committed(heap, heap_flags, desc.base(), layout, iid, out)
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(RESOURCE, this, iid, out, answers)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Resource>(this)
}

/// `GetGPUVirtualAddress`: on the console, where the resource is in memory.
extern "system" fn gpu_address(this: This) -> u64 {
    resource(this).address
}

/// `Map(subresource, read range, out)`: on the console a resource's memory is the processor's
/// already, at the resource's address. A texture's other subresources lie inside its tiled
/// layout; one asked for is in the log and gets the start, until a title is seen to map one.
extern "system" fn map(this: This, subresource: u32, _read: *const u8, out: *mut *mut u8) -> HRESULT {
    let r = resource(this);
    if subresource != 0 && r.desc.dimension != BUFFER {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| tracing::warn!(subresource, desc = ?r.desc, "a texture subresource mapped: given the texture's start"));
    }
    // SAFETY: the title's out pointer (null is tolerated, as on PC).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = r.address as *mut u8;
    }
    object::S_OK
}

/// `Unmap(subresource, written range)`: nothing to give back. (Where the B580 has its own copy
/// of the memory, what the processor wrote is for it to take.)
extern "system" fn unmap(_this: This, _subresource: u32, _written: *const u8) {}

/// Whether `this` is one of ArcLab's resources: its first word is this table's address.
fn is_resource(this: This) -> bool {
    // SAFETY: a pointer the title passes, to one of its objects or to its stack: both are
    // readable for a word.
    !this.is_null() && unsafe { this.cast::<*const ()>().read() } == FUNCTIONS.0.as_ptr().cast()
}

/// `GetDesc`: the 56-byte description, through a pointer for the result, returned. C++ calls
/// pass the resource first and the pointer second (the title's and AMD's upscaler's calls);
/// calls through C function pointers pass the pointer first (as the title's calls of
/// `GetCustomHeapProperties` do): whichever argument is the resource is taken as it.
extern "system" fn desc(a: This, b: *mut ResourceDesc) -> *mut ResourceDesc {
    let (this, out) = if is_resource(a) {
        (a, b)
    } else {
        (b.cast_const().cast(), a.cast_mut().cast())
    };
    if !is_resource(this) || out.is_null() {
        return out;
    }
    // SAFETY: checked non-null; the caller's room for the description.
    unsafe { out.write(resource(this).desc) };
    out
}

/// The resource's table: what ArcLab has written, then [`object::missing`] everywhere else.
static FUNCTIONS: Table = {
    let mut t = missing_table!(RESOURCE);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t.0[8] = map as *const (); // 0x40
    t.0[9] = unmap as *const (); // 0x48
    t.0[10] = desc as *const (); // 0x50
    t.0[11] = gpu_address as *const ();
    t
};

/// Device method `GetCopyableFootprints(desc, first subresource, count, base offset, layouts,
/// row counts, row sizes, total)`: where each subresource goes in a buffer that copies into
/// or out of a texture. The B580's own answer, since ArcLab's copies follow the PC's rules;
/// the console's layout and its own flags are left out of the description first (a linear
/// buffer's layout does not depend on the texture's tiling).
///
/// # Safety
/// Called by title code with its own pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn copyable_footprints(
    _device: This,
    desc: *const ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    // SAFETY: the title's description (null is refused).
    let Some(&d) = (unsafe { desc.as_ref() }) else {
        return;
    };
    let Ok(card) = crate::adapter::host() else {
        return;
    };
    // SAFETY: the same 56-byte structure.
    let mut pc: D3D12_RESOURCE_DESC = unsafe { std::mem::transmute(d) };
    // Neither the texture's tiling nor what it may be used as changes a linear buffer's
    // layout, and the PC checks both as for a resource it would make: a format the B580 does
    // not render to (the AMD upscaler's R9G9B9E5 with unordered access) made it answer that
    // there is no layout.
    // A buffer's layout must stay the PC's only one for buffers, row-major.
    pc.Layout = if d.dimension == BUFFER {
        windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_ROW_MAJOR
    } else {
        Default::default()
    };
    pc.Flags = Default::default();
    // SAFETY: a plain D3D12 call with the caller's outputs (null ones are left out).
    unsafe {
        card.device.GetCopyableFootprints(
            &pc,
            first,
            count,
            base,
            (!layouts.is_null()).then_some(layouts),
            (!rows.is_null()).then_some(rows),
            (!row_sizes.is_null()).then_some(row_sizes),
            (!total.is_null()).then_some(total),
        )
    };
    // SAFETY: the title's total, written just now (null is left out).
    if let Some(&t) = unsafe { total.as_ref() }
        && t == u64::MAX
    {
        tracing::warn!(?d, first, count, "the B580 has no copy layout for this texture");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(dimension: u32, width: u64, height: u32, format: u32, flags: u32) -> ResourceDesc {
        ResourceDesc {
            dimension,
            alignment: 0,
            width,
            height,
            depth_or_array_size: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags,
        }
    }

    #[test]
    fn buffers_take_their_width_in_64_kib() {
        let info = footprint(&desc(BUFFER, 182_452_224, 1, 0, 0x20004)).unwrap();
        assert_eq!(
            info,
            AllocationInfo {
                size: 182_452_224,
                alignment: KIB_64
            }
        );
        let info = footprint(&desc(BUFFER, 100, 1, 0, 0)).unwrap();
        assert_eq!(
            info,
            AllocationInfo {
                size: KIB_64,
                alignment: KIB_64
            }
        );
    }

    #[test]
    fn a_1080p_render_target_takes_whole_64_kib_blocks() {
        // R8G8B8A8_UNORM (28), render target: the 64 KiB render target mode.
        let info = footprint(&desc(TEXTURE_2D, 1920, 1080, 28, RENDER_TARGET)).unwrap();
        assert_eq!(info.alignment, KIB_64);
        assert!(
            info.size >= 1920 * 1080 * 4 && info.size.is_multiple_of(KIB_64),
            "{info:?}"
        );
    }

    #[test]
    fn placed_one_after_another() {
        let a = desc(BUFFER, 100, 1, 0, 0);
        let b = desc(BUFFER, KIB_64 + 1, 1, 0, 0);
        let mut each = Vec::new();
        assert_eq!(
            place([a, b].into_iter(), |i, one| each.push((i, one))),
            AllocationInfo {
                size: 3 * KIB_64,
                alignment: KIB_64
            }
        );
        assert_eq!(
            each,
            [
                (
                    0,
                    AllocationInfo1 {
                        offset: 0,
                        alignment: KIB_64,
                        size: KIB_64
                    }
                ),
                (
                    1,
                    AllocationInfo1 {
                        offset: KIB_64,
                        alignment: KIB_64,
                        size: 2 * KIB_64
                    }
                ),
            ]
        );
        let unknown = desc(9, 1, 1, 0, 0);
        assert_eq!(place([a, unknown].into_iter(), |_, _| ()).size, u64::MAX);
    }

    /// The newer description's call, as the title makes it: one description, one entry.
    #[test]
    fn the_newer_call_answers_through_its_first_pointer() {
        let d = desc(TEXTURE_2D, 1920, 1080, 28, RENDER_TARGET);
        let d1 = ResourceDesc1 {
            dimension: d.dimension,
            alignment: d.alignment,
            width: d.width,
            height: d.height,
            depth_or_array_size: d.depth_or_array_size,
            mip_levels: d.mip_levels,
            format: d.format,
            sample_count: d.sample_count,
            sample_quality: d.sample_quality,
            layout: d.layout,
            flags: d.flags,
            feedback_region: [0; 3],
        };
        let mut out = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        let mut each = AllocationInfo1 {
            offset: 1,
            alignment: 1,
            size: 1,
        };
        // SAFETY: valid pointers; the device is not read.
        let back = unsafe { allocation_info2(&raw mut out, std::ptr::null(), 1, 1, &d1, &raw mut each) };
        assert_eq!(back, &raw mut out);
        assert_eq!(out, footprint(&d).unwrap());
        assert_eq!((each.offset, each.size), (0, out.size));
        assert!(
            out.size >> 32 == 0,
            "the title asserts on sizes of 4 GiB and more"
        );
    }
}
