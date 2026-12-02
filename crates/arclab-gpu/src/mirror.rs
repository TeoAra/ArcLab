//! The B580's descriptor heaps: one view heap and one sampler heap, each distinct view of the
//! title's once.
//!
//! The title's shader-visible view heap has 1,245,184 records; the B580 takes 1,000,000 views
//! in a shader-visible heap at most (measured by the probe `heap_sizes_the_card_takes`), so its
//! heap cannot follow the title's slot for slot. Translated shaders go through the title's own
//! records instead (`arclab-shader`'s `Records`): a shader that picks the descriptor at a title
//! heap index reads the title's record there, from the title's memory in place, and takes the
//! B580 slot the record holds ([`descriptor::Record::pool`]). ArcLab writes that slot into
//! every record it writes, and the title's own copies of records carry it along, so copies
//! cost the processor nothing.
//!
//! A view's slot is its number (`descriptor::view`), and its B580 descriptor is made when the
//! title first makes the view. Slot 0 and [`LAST_VIEW`] hold null views. Buffer views and
//! constant buffers also have a raw twin at [`TWINS`] + slot, which shaders read raw bytes
//! through (`set_raw_views`); with constant buffers read as raw bytes (`set_constants_raw`)
//! a constant buffer needs no 256-byte alignment, which the title's do not have. The host's
//! table of words ([`SLOT_STRIDES`]) holds each buffer view's element size and title address,
//! by slot, in card memory the processor writes (Resizable BAR).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use arclab_shader::emit::{SLOT_STRIDES_BYTES, SLOT_STRIDES_COUNT, VIEW_ADDRESSES};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};

use crate::descriptor::{self, View, ViewKind};
use crate::{adapter, inplace, pipeline, resource, texture};

/// The B580 view heap's slots: the most a shader-visible heap of the card takes.
pub const VIEW_SLOTS: u32 = 1_000_000;
/// Where raw twins start: a power of two above every view slot.
pub const TWINS: u32 = 1 << 19;
/// The last view slot, kept null: slots read past it come here (and their twins stay inside
/// the heap: `TWINS + LAST_VIEW` is its last slot).
pub const LAST_VIEW: u32 = VIEW_SLOTS - 1 - TWINS;
/// The B580 sampler heap's slots, the last kept null.
pub const SAMPLER_SLOTS: u32 = 2048;
pub const LAST_SAMPLER: u32 = SAMPLER_SLOTS - 1;

/// The heaps, their CPU starts and steps, and what is in them.
pub struct Heaps {
    pub views: ID3D12DescriptorHeap,
    pub samplers: ID3D12DescriptorHeap,
    cpu: [usize; 2],
    step: [usize; 2],
    /// View numbers whose slots are made.
    made: HashSet<u32>,
    /// Sampler slots by view number.
    sampler_slots: HashMap<u32, u32>,
    /// The table of words, mapped.
    words: *mut u32,
    /// Its card address.
    pub words_gpu: u64,
    _words: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded; the mapping is written under the mutex.
unsafe impl Send for Heaps {}

static HEAPS: OnceLock<Option<Mutex<Heaps>>> = OnceLock::new();

/// Slots made, sampler slots made, and buffer views whose memory the card could not take.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn heap(
    device: &ID3D12Device,
    kind: D3D12_DESCRIPTOR_HEAP_TYPE,
    slots: u32,
) -> Option<(ID3D12DescriptorHeap, usize, usize)> {
    let desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: kind,
        NumDescriptors: slots,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: plain D3D12 calls.
    unsafe {
        let h: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&desc)
            .map_err(|e| tracing::error!(slots, error = %e, "the B580 made no descriptor heap"))
            .ok()?;
        let cpu = h.GetCPUDescriptorHandleForHeapStart().ptr;
        Some((h, cpu, device.GetDescriptorHandleIncrementSize(kind) as usize))
    }
}

/// The table of words: card memory the processor writes, else upload memory.
fn words_buffer(device: &ID3D12Device) -> Option<(ID3D12Resource, *mut u32, u64)> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(SLOT_STRIDES_BYTES),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    for kind in [D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_HEAP_TYPE_UPLOAD] {
        let props = D3D12_HEAP_PROPERTIES {
            Type: kind,
            ..Default::default()
        };
        let state = if kind == D3D12_HEAP_TYPE_UPLOAD {
            D3D12_RESOURCE_STATE_GENERIC_READ
        } else {
            D3D12_RESOURCE_STATE_COMMON
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain D3D12 calls; the mapping stays for the process's life.
        unsafe {
            if device
                .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
                .is_err()
            {
                continue;
            }
            let Some(made) = made else { continue };
            let mut at: *mut core::ffi::c_void = std::ptr::null_mut();
            if made.Map(0, None, Some(&mut at)).is_err() {
                continue;
            }
            std::ptr::write_bytes(at.cast::<u8>(), 0, SLOT_STRIDES_BYTES as usize);
            let gpu = made.GetGPUVirtualAddress();
            tracing::info!(
                resizable_bar = kind == D3D12_HEAP_TYPE_GPU_UPLOAD,
                "the table of buffer view words"
            );
            return Some((made, at.cast(), gpu));
        }
    }
    None
}

/// The B580's heaps, made on first use.
pub fn heaps() -> Option<&'static Mutex<Heaps>> {
    HEAPS
        .get_or_init(|| {
            let card = adapter::host().ok()?;
            let (views, vcpu, vstep) =
                heap(&card.device, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, VIEW_SLOTS)?;
            let (samplers, scpu, sstep) =
                heap(&card.device, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLER_SLOTS)?;
            let (words_resource, words, words_gpu) = words_buffer(&card.device)?;
            let h = Heaps {
                views,
                samplers,
                cpu: [vcpu, scpu],
                step: [vstep, sstep],
                made: HashSet::new(),
                sampler_slots: HashMap::new(),
                words,
                words_gpu,
                _words: words_resource,
            };
            // The null slots: 0 and the last, and their twins.
            for slot in [0, LAST_VIEW] {
                null_view(h.view_at(slot));
                null_raw(h.view_at(TWINS + slot));
            }
            for slot in [0, LAST_SAMPLER] {
                default_sampler(h.sampler_at(slot));
            }
            tracing::info!(
                VIEW_SLOTS,
                TWINS,
                LAST_VIEW,
                SAMPLER_SLOTS,
                "the B580's descriptor heaps"
            );
            Some(Mutex::new(h))
        })
        .as_ref()
}

impl Heaps {
    fn view_at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu[0] + slot as usize * self.step[0],
        }
    }

    fn sampler_at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu[1] + slot as usize * self.step[1],
        }
    }

    /// Writes buffer view words: its element size at `slot`, its title address in the second
    /// table.
    fn word(&self, slot: u32, size: u32, address: u64) {
        if slot >= SLOT_STRIDES_COUNT {
            return;
        }
        // SAFETY: the mapped table, `SLOT_STRIDES_BYTES` long.
        unsafe {
            *self.words.add(slot as usize) = size;
            let at = self.words.add((VIEW_ADDRESSES / 4) as usize + slot as usize * 2);
            *at = address as u32;
            *at.add(1) = (address >> 32) as u32;
        }
    }
}

/// The B580 slot of the title's view numbered `id` of `kind`, its descriptor made on first use:
/// what ArcLab writes into the record (0 for none, and for target and depth views, which no
/// shader reads).
pub fn place(id: u32, view: &View) -> u32 {
    let Some(heaps) = heaps() else { return 0 };
    let mut h = heaps.lock().unwrap_or_else(|e| e.into_inner());
    match view.kind {
        ViewKind::Target | ViewKind::Depth => 0,
        ViewKind::Sampler | ViewKind::ConsoleSampler => {
            if let Some(&slot) = h.sampler_slots.get(&id) {
                return slot;
            }
            let slot = h.sampler_slots.len() as u32 + 1;
            if slot >= LAST_SAMPLER {
                static TOLD: std::sync::Once = std::sync::Once::new();
                TOLD.call_once(|| tracing::warn!("more distinct samplers than the B580's heap holds"));
                return LAST_SAMPLER;
            }
            sampler(view, h.sampler_at(slot));
            h.sampler_slots.insert(id, slot);
            COUNTS[1].fetch_add(1, Ordering::Relaxed);
            slot
        }
        _ => {
            if id >= LAST_VIEW {
                static TOLD: std::sync::Once = std::sync::Once::new();
                TOLD.call_once(|| tracing::warn!("more distinct views than the B580's heap holds"));
                return LAST_VIEW;
            }
            if h.made.insert(id) {
                make(&h, view, id);
                COUNTS[0].fetch_add(1, Ordering::Relaxed);
            }
            id
        }
    }
}

/// The view slots made over each B580 texture (by its address in ArcLab's memory).
static BY_TEXTURE: LazyLock<Mutex<HashMap<usize, Vec<u32>>>> = LazyLock::new(Default::default);

/// Makes the views of the textures retired since (`texture.rs`) null views, so that a shader
/// that still reads one gets zeros, and frees their numbers to be made again if the title makes
/// the same view later; the textures are let go once the card has run what was submitted until
/// now. Called before each submission.
pub(crate) fn retire_pending() {
    let retired = texture::take_retired();
    if retired.is_empty() {
        return;
    }
    if let Some(heaps) = heaps() {
        let mut h = heaps.lock().unwrap_or_else(|e| e.into_inner());
        let mut by = BY_TEXTURE.lock().unwrap_or_else(|e| e.into_inner());
        for t in &retired {
            for id in by
                .remove(&(std::sync::Arc::as_ptr(t) as usize))
                .unwrap_or_default()
            {
                null_view(h.view_at(id));
                h.made.remove(&id);
            }
        }
    }
    texture::hold_until_done(retired, crate::queue::submitted());
}

fn null_view(cpu: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Ok(card) = adapter::host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    // SAFETY: a null view into a slot of ours.
    unsafe { card.device.CreateShaderResourceView(None, Some(&desc), cpu) };
}

/// A raw view of nothing: reads give zeros.
fn null_raw(cpu: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Ok(card) = adapter::host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: 1,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    // SAFETY: a null view into a slot of ours.
    unsafe { card.device.CreateShaderResourceView(None, Some(&desc), cpu) };
}

fn default_sampler(cpu: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Ok(card) = adapter::host() else { return };
    let desc = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    // SAFETY: a plain D3D12 call into a slot of ours.
    unsafe { card.device.CreateSampler(&desc, cpu) };
}

/// `(most detailed, levels)` of a view's mips fitted to a texture of `total` levels (`u32::MAX`
/// levels: all from the most detailed on); `None` when the view starts past them.
fn fit_mips(most: u32, levels: u32, total: u32) -> Option<(u32, u32)> {
    (most < total).then(|| {
        let levels = if levels == u32::MAX {
            u32::MAX
        } else {
            levels.clamp(1, total - most)
        };
        (most, levels)
    })
}

/// `(first, count)` of a view's slices fitted to a texture of `total`; `None` when the view
/// starts past them.
fn fit_slices(first: u32, count: u32, total: u32) -> Option<(u32, u32)> {
    (first < total).then(|| (first, count.clamp(1, total - first)))
}

/// The title's shader resource view fitted to the B580's texture: its mips, slices and cubes cut
/// to what the texture has. The PC's runtime takes a view that runs past its texture as a
/// reason to remove the device (`CreateShaderResourceView` returns nothing): measured after the
/// first A press, a view of 15 mips over a texture of 1, then the device removed. `None` when
/// the view does not fit at all (another kind of texture, or starting past its end); `Some(true)`
/// when it was cut.
fn fit_srv(d: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, texture: &D3D12_RESOURCE_DESC) -> Option<bool> {
    let mips = u32::from(texture.MipLevels.max(1));
    let slices = u32::from(texture.DepthOrArraySize.max(1));
    let kind = texture.Dimension;
    // SAFETY: the union is 24 bytes of plain words.
    let before: [u32; 6] = unsafe { std::mem::transmute_copy(&d.Anonymous) };
    // SAFETY: each arm reads and writes the union's member its view dimension names.
    unsafe {
        let a = &mut d.Anonymous;
        match d.ViewDimension {
            D3D12_SRV_DIMENSION_TEXTURE1D if kind == D3D12_RESOURCE_DIMENSION_TEXTURE1D => {
                let t = &mut a.Texture1D;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
            }
            D3D12_SRV_DIMENSION_TEXTURE1DARRAY if kind == D3D12_RESOURCE_DIMENSION_TEXTURE1D => {
                let t = &mut a.Texture1DArray;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
                (t.FirstArraySlice, t.ArraySize) = fit_slices(t.FirstArraySlice, t.ArraySize, slices)?;
            }
            D3D12_SRV_DIMENSION_TEXTURE2D if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let t = &mut a.Texture2D;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
            }
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let t = &mut a.Texture2DArray;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
                (t.FirstArraySlice, t.ArraySize) = fit_slices(t.FirstArraySlice, t.ArraySize, slices)?;
            }
            D3D12_SRV_DIMENSION_TEXTURE2DMS if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {}
            D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let t = &mut a.Texture2DMSArray;
                (t.FirstArraySlice, t.ArraySize) = fit_slices(t.FirstArraySlice, t.ArraySize, slices)?;
            }
            D3D12_SRV_DIMENSION_TEXTURE3D if kind == D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
                let t = &mut a.Texture3D;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
            }
            D3D12_SRV_DIMENSION_TEXTURECUBE if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D && slices >= 6 => {
                let t = &mut a.TextureCube;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
            }
            D3D12_SRV_DIMENSION_TEXTURECUBEARRAY if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let t = &mut a.TextureCubeArray;
                (t.MostDetailedMip, t.MipLevels) = fit_mips(t.MostDetailedMip, t.MipLevels, mips)?;
                if t.First2DArrayFace + 6 > slices {
                    return None;
                }
                t.NumCubes = t.NumCubes.clamp(1, (slices - t.First2DArrayFace) / 6);
            }
            _ => return None,
        }
    }
    // SAFETY: as above.
    let after: [u32; 6] = unsafe { std::mem::transmute_copy(&d.Anonymous) };
    Some(before != after)
}

/// The title's unordered access view fitted to the B580's texture as [`fit_srv`] does: its mip
/// and slices cut to what the texture has.
fn fit_uav(d: &mut D3D12_UNORDERED_ACCESS_VIEW_DESC, texture: &D3D12_RESOURCE_DESC) -> Option<bool> {
    let mips = u32::from(texture.MipLevels.max(1));
    let slices = u32::from(texture.DepthOrArraySize.max(1));
    let kind = texture.Dimension;
    // SAFETY: as above, the union is 16 bytes of plain words.
    let before: [u32; 4] = unsafe { std::mem::transmute_copy(&d.Anonymous) };
    // SAFETY: each arm reads and writes the union's member its view dimension names.
    unsafe {
        let a = &mut d.Anonymous;
        match d.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE1D if kind == D3D12_RESOURCE_DIMENSION_TEXTURE1D => {
                (a.Texture1D.MipSlice < mips).then_some(())?;
            }
            D3D12_UAV_DIMENSION_TEXTURE1DARRAY if kind == D3D12_RESOURCE_DIMENSION_TEXTURE1D => {
                let t = &mut a.Texture1DArray;
                (t.MipSlice < mips).then_some(())?;
                (t.FirstArraySlice, t.ArraySize) = fit_slices(t.FirstArraySlice, t.ArraySize, slices)?;
            }
            D3D12_UAV_DIMENSION_TEXTURE2D if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                (a.Texture2D.MipSlice < mips).then_some(())?;
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY if kind == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let t = &mut a.Texture2DArray;
                (t.MipSlice < mips).then_some(())?;
                (t.FirstArraySlice, t.ArraySize) = fit_slices(t.FirstArraySlice, t.ArraySize, slices)?;
            }
            D3D12_UAV_DIMENSION_TEXTURE3D if kind == D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
                let t = &mut a.Texture3D;
                (t.MipSlice < mips).then_some(())?;
                let depth = (slices >> t.MipSlice).max(1);
                (t.FirstWSlice, t.WSize) = fit_slices(t.FirstWSlice, t.WSize, depth)?;
            }
            _ => return None,
        }
    }
    // SAFETY: as above.
    let after: [u32; 4] = unsafe { std::mem::transmute_copy(&d.Anonymous) };
    Some(before != after)
}

fn told(what: &'static str) {
    static SEEN: LazyLock<Mutex<HashMap<&'static str, u64>>> = LazyLock::new(Default::default);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let n = seen.entry(what).or_insert(0);
    *n += 1;
    if *n == 1 || n.is_power_of_two() {
        tracing::warn!(times = *n, what, "a title view the B580 descriptor leaves out");
    }
}

/// The PC description words as a description.
///
/// # Safety
/// `T` is a plain description of at most 27 words.
unsafe fn words_as<T: Copy>(words: &[u32; 27]) -> T {
    // SAFETY: as the caller says.
    unsafe { words.as_ptr().cast::<T>().read_unaligned() }
}

fn sampler(view: &View, cpu: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Ok(card) = adapter::host() else { return };
    if view.kind != ViewKind::Sampler {
        told("a console sampler (a linear one stands in)");
        default_sampler(cpu);
        return;
    }
    // SAFETY: a PC sampler description, 13 words.
    let desc: D3D12_SAMPLER_DESC = unsafe { words_as(&view.desc) };
    // SAFETY: a plain D3D12 call into a slot of ours.
    unsafe { card.device.CreateSampler(&desc, cpu) };
}

/// Bytes per element of a typed buffer view's format (0 where it is not known).
fn format_bytes(format: u32) -> u32 {
    match format {
        1..=4 => 16,
        5..=8 => 12,
        9..=22 => 8,
        23..=47 => 4,
        48..=59 => 2,
        60..=65 => 1,
        87..=93 => 4,
        _ => 0,
    }
}

/// Makes view `id`'s descriptor at its slot, and its raw twin.
fn make(h: &Heaps, v: &View, id: u32) {
    let Ok(card) = adapter::host() else { return };
    let device = &card.device;
    let at = h.view_at(id);
    let twin = h.view_at(TWINS + id);
    let rdesc = descriptor::resource_desc(&v.resource);
    let is_buffer = v.kind == ViewKind::Constant || rdesc.dimension == resource::BUFFER;
    if is_buffer {
        let bytes = match v.kind {
            ViewKind::Constant => u64::from(v.desc[2]).max(16),
            _ if rdesc.width > 0 => rdesc.width,
            _ => 16,
        };
        let Some(w) = (v.address != 0)
            .then(|| inplace::window(v.address, bytes))
            .flatten()
        else {
            if v.address != 0 {
                COUNTS[2].fetch_add(1, Ordering::Relaxed);
            }
            null_view(at);
            null_raw(twin);
            return;
        };
        let offset = v.address - w.start;
        let room = w.end - v.address;
        // The raw twin: from the view's address on 16 bytes, what is left of it.
        let first = offset / 16 * 16;
        let raw_len = (bytes + (offset - first)).min(w.end - w.start - first);
        let raw_elements = (raw_len / 4).clamp(1, u64::from(u32::MAX)) as u32;
        let twin_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first / 4,
                    NumElements: raw_elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: first / 4,
                    NumElements: raw_elements,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        };
        // SAFETY: plain D3D12 calls into slots of ours, over a live window buffer.
        unsafe {
            match v.kind {
                ViewKind::Constant => {
                    if v.address.is_multiple_of(256) {
                        let size = bytes.next_multiple_of(256).min(room / 256 * 256).max(256) as u32;
                        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                            BufferLocation: w.gpu_address(v.address),
                            SizeInBytes: size,
                        };
                        device.CreateConstantBufferView(Some(&desc), at);
                    } else {
                        // (read as raw bytes through the twin)
                        null_view(at);
                    }
                    device.CreateShaderResourceView(&w.buffer, Some(&twin_desc), twin);
                    h.word(id, 4, v.address);
                }
                ViewKind::Shader => {
                    // SAFETY: a PC shader resource view description, 10 words.
                    let title: D3D12_SHADER_RESOURCE_VIEW_DESC = words_as(&v.desc);
                    let b = title.Anonymous.Buffer;
                    let stride = b.StructureByteStride;
                    let format = pipeline::pc_format(title.Format.0 as u32);
                    let raw = b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
                    let size = if stride > 0 {
                        stride
                    } else if raw {
                        4
                    } else {
                        format_bytes(format).max(1)
                    };
                    let elements = (room / u64::from(size))
                        .min(u64::from(b.NumElements.max(1)))
                        .clamp(1, u64::from(u32::MAX)) as u32;
                    if raw || format == 0 && stride == 0 || !offset.is_multiple_of(u64::from(size)) {
                        device.CreateShaderResourceView(&w.buffer, Some(&twin_desc), at);
                    } else {
                        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: if stride > 0 {
                                DXGI_FORMAT_UNKNOWN
                            } else {
                                DXGI_FORMAT(format as i32)
                            },
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    FirstElement: offset / u64::from(size),
                                    NumElements: elements,
                                    StructureByteStride: stride,
                                    Flags: D3D12_BUFFER_SRV_FLAG_NONE,
                                },
                            },
                        };
                        device.CreateShaderResourceView(&w.buffer, Some(&desc), at);
                    }
                    device.CreateShaderResourceView(&w.buffer, Some(&twin_desc), twin);
                    h.word(id, size, v.address);
                }
                _ => {
                    // SAFETY: a PC unordered access view description, 10 words.
                    let title: D3D12_UNORDERED_ACCESS_VIEW_DESC = words_as(&v.desc);
                    let b = title.Anonymous.Buffer;
                    let stride = b.StructureByteStride;
                    let format = pipeline::pc_format(title.Format.0 as u32);
                    let raw = b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
                    let size = if stride > 0 {
                        stride
                    } else if raw {
                        4
                    } else {
                        format_bytes(format).max(1)
                    };
                    let elements = (room / u64::from(size))
                        .min(u64::from(b.NumElements.max(1)))
                        .clamp(1, u64::from(u32::MAX)) as u32;
                    if raw || format == 0 && stride == 0 || !offset.is_multiple_of(u64::from(size)) {
                        device.CreateUnorderedAccessView(&w.buffer, None, Some(&raw_uav), at);
                    } else {
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: if stride > 0 {
                                DXGI_FORMAT_UNKNOWN
                            } else {
                                DXGI_FORMAT(format as i32)
                            },
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    FirstElement: offset / u64::from(size),
                                    NumElements: elements,
                                    StructureByteStride: stride,
                                    ..Default::default()
                                },
                            },
                        };
                        device.CreateUnorderedAccessView(&w.buffer, None, Some(&desc), at);
                    }
                    device.CreateUnorderedAccessView(&w.buffer, None, Some(&raw_uav), twin);
                    h.word(id, size, v.address);
                }
            }
        }
        return;
    }
    null_raw(twin);
    match v.kind {
        ViewKind::Shader | ViewKind::Unordered => {
            let Some(t) = texture::of(v.address, &rdesc) else {
                told("a texture view of a texture the B580 has no side of");
                null_view(at);
                return;
            };
            // Which slots name the texture, for making them null views if it is retired.
            BY_TEXTURE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(std::sync::Arc::as_ptr(&t) as usize)
                .or_default()
                .push(id);
            if v.kind == ViewKind::Shader {
                describe_texture(v.address, &rdesc);
                // A texture the title fills is brought to the card (`upload.rs`).
                crate::upload::watch(v.address, &rdesc, &t);
            }
            let format = |f: u32| -> DXGI_FORMAT {
                let f = pipeline::pc_format(f);
                if f == pipeline::pc_format(rdesc.format) || f == 0 {
                    texture::view_format(t.format)
                } else {
                    texture::view_format(DXGI_FORMAT(f as i32))
                }
            };
            let words = v.desc;
            // SAFETY: plain D3D12 calls into slots of ours, over a live texture; the words are
            // the title's PC descriptions, 10 words each.
            unsafe {
                let real = t.texture.GetDesc();
                if v.kind == ViewKind::Shader {
                    let mut desc = (words[..10] != [0; 10]).then(|| {
                        let mut d: D3D12_SHADER_RESOURCE_VIEW_DESC = words_as(&words);
                        d.Format = format(d.Format.0 as u32);
                        d
                    });
                    if let Some(d) = desc.as_mut() {
                        match fit_srv(d, &real) {
                            None => {
                                told("a texture view that does not fit the B580's texture");
                                null_view(at);
                                return;
                            }
                            Some(true) => told("a texture view cut to fit the B580's texture (made)"),
                            Some(false) => {}
                        }
                    }
                    device.CreateShaderResourceView(&t.texture, desc.as_ref().map(|d| d as *const _), at);
                } else if t.unordered {
                    let mut desc = (words[..10] != [0; 10]).then(|| {
                        let mut d: D3D12_UNORDERED_ACCESS_VIEW_DESC = words_as(&words);
                        d.Format = format(d.Format.0 as u32);
                        d
                    });
                    if let Some(d) = desc.as_mut() {
                        match fit_uav(d, &real) {
                            None => {
                                told("an unordered access view that does not fit the B580's texture");
                                null_view(at);
                                return;
                            }
                            Some(true) => {
                                told("an unordered access view cut to fit the B580's texture (made)")
                            }
                            Some(false) => {}
                        }
                    }
                    device.CreateUnorderedAccessView(
                        &t.texture,
                        None,
                        desc.as_ref().map(|d| d as *const _),
                        at,
                    );
                } else {
                    told("an unordered access view of a texture the B580 made without unordered access");
                    null_view(at);
                }
            }
        }
        _ => {
            told("a view of a kind shaders do not read");
            null_view(at);
        }
    }
}

/// For measuring what the title's textures hold when shaders first get a view of them: the
/// first 48 in the log with their layout, how much of their console memory is committed, and
/// how much of a sample of it is not zero.
fn describe_texture(address: u64, desc: &resource::ResourceDesc) {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if SEEN.fetch_add(1, Ordering::Relaxed) >= 48 {
        return;
    }
    let size = resource::texture_layout(desc).map_or(0, |t| t.size);
    // Committed bytes from the start, run by run.
    let mut committed = 0u64;
    while committed < size {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of this process's memory into our own structure.
        let got = unsafe {
            VirtualQuery(
                Some((address + committed) as *const _),
                &mut info,
                size_of_val(&info),
            )
        };
        if got == 0 || info.State != MEM_COMMIT {
            break;
        }
        committed = (info.BaseAddress as u64 + info.RegionSize as u64 - address).min(size);
    }
    // 256 samples of 8 bytes over the committed part.
    let mut nonzero = 0;
    if committed >= 8 {
        for k in 0..256u64 {
            let at = address + (committed - 8) * k / 255 / 8 * 8;
            // SAFETY: committed memory of the title's, as just found.
            if unsafe { (at as *const u64).read_volatile() } != 0 {
                nonzero += 1;
            }
        }
    }
    tracing::info!(
        address = format_args!("{address:#x}"),
        width = desc.width,
        height = desc.height,
        array = desc.depth_or_array_size,
        mips = desc.mip_levels,
        format = desc.format,
        layout = format_args!("{:#x}", desc.layout),
        flags = format_args!("{:#x}", desc.flags),
        console_bytes = size,
        committed,
        nonzero_samples_of_256 = nonzero,
        "a title texture shaders get a view of"
    );
}

/// View slots made, sampler slots made, and buffer views not taken in place, so far.
pub fn counts() -> (u64, u64, u64) {
    (
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many views a shader-visible heap of the card takes.
    #[test]
    #[ignore = "a probe of the target machine's card: cargo test -p arclab-gpu heap_sizes -- --ignored --nocapture"]
    fn heap_sizes_the_card_takes() {
        let card = adapter::host().expect("a card");
        for slots in [
            1_000_000u32,
            1_245_185,
            2_097_152,
            3_342_337,
            4_000_000,
            4_194_304,
        ] {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: slots,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            // SAFETY: a plain D3D12 call.
            let made: windows::core::Result<ID3D12DescriptorHeap> =
                unsafe { card.device.CreateDescriptorHeap(&desc) };
            println!("{} ({slots} views): {:?}", card.name, made.as_ref().map(|_| ()));
        }
    }

    /// Views are cut to the B580's texture, or left out when they cannot fit (the device's
    /// removal after the first A press came from a view of 15 mips over a texture of 1).
    #[test]
    fn views_are_fitted_to_their_textures() {
        let texture = |dimension, mips: u16, slices: u16| D3D12_RESOURCE_DESC {
            Dimension: dimension,
            Width: 64,
            Height: 64,
            MipLevels: mips,
            DepthOrArraySize: slices,
            ..Default::default()
        };
        let flat = texture(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1, 1);
        let srv = |dimension, set: &dyn Fn(&mut D3D12_SHADER_RESOURCE_VIEW_DESC_0)| {
            let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                ViewDimension: dimension,
                ..Default::default()
            };
            set(&mut d.Anonymous);
            d
        };
        // The measured case: 15 mips of a texture of 1 become 1.
        let mut d = srv(D3D12_SRV_DIMENSION_TEXTURE2D, &|a| a.Texture2D.MipLevels = 15);
        assert_eq!(fit_srv(&mut d, &flat), Some(true));
        // SAFETY: the member the dimension names.
        assert_eq!(unsafe { d.Anonymous.Texture2D.MipLevels }, 1);
        // All mips stay all; a view that fits stays as it is.
        let mut d = srv(D3D12_SRV_DIMENSION_TEXTURE2D, &|a| {
            a.Texture2D.MipLevels = u32::MAX
        });
        assert_eq!(fit_srv(&mut d, &flat), Some(false));
        // Past the last mip, or another kind of texture: no view.
        let mut d = srv(D3D12_SRV_DIMENSION_TEXTURE2D, &|a| {
            a.Texture2D.MostDetailedMip = 3;
            a.Texture2D.MipLevels = 1;
        });
        assert_eq!(fit_srv(&mut d, &flat), None);
        let mut d = srv(D3D12_SRV_DIMENSION_TEXTURE3D, &|a| a.Texture3D.MipLevels = 1);
        assert_eq!(fit_srv(&mut d, &flat), None);
        // Slices cut to the texture's; a cube array needs six of them.
        let four = texture(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1, 4);
        let mut d = srv(D3D12_SRV_DIMENSION_TEXTURE2DARRAY, &|a| {
            a.Texture2DArray.MipLevels = 1;
            a.Texture2DArray.FirstArraySlice = 2;
            a.Texture2DArray.ArraySize = 8;
        });
        assert_eq!(fit_srv(&mut d, &four), Some(true));
        // SAFETY: as above.
        assert_eq!(unsafe { d.Anonymous.Texture2DArray.ArraySize }, 2);
        let mut d = srv(D3D12_SRV_DIMENSION_TEXTURECUBEARRAY, &|a| {
            a.TextureCubeArray.MipLevels = 1;
            a.TextureCubeArray.NumCubes = 1;
        });
        assert_eq!(fit_srv(&mut d, &four), None);
        // Unordered access: a mip past the last is no view; slices are cut.
        let mut u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        u.Anonymous.Texture2D.MipSlice = 2;
        assert_eq!(fit_uav(&mut u, &flat), None);
        let mut u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2DARRAY,
            ..Default::default()
        };
        u.Anonymous.Texture2DArray.ArraySize = 9;
        assert_eq!(fit_uav(&mut u, &four), Some(true));
        // SAFETY: as above.
        assert_eq!(unsafe { u.Anonymous.Texture2DArray.ArraySize }, 4);
    }
}
