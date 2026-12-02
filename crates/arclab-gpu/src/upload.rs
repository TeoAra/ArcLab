//! Textures the title fills itself (movie frames, menus, loaded textures), brought to the
//! B580: their console memory, in the console GPU's tiled layouts, detiled into upload memory
//! and copied into their B580 textures, again whenever the memory changes.
//!
//! Only textures no GPU work writes are brought up (no render target, unordered access or
//! depth use): the card's own copy is the truth for the others. A texture is watched from the
//! first view of it a shader can read; at a queue's submission, at most once every 16 ms, each
//! watched texture's memory is hashed (all of it up to 4 MiB, else 512 samples of 8 KiB), and
//! the ones that changed are uploaded on that queue, ahead of the title's lists. Mips whose
//! memory is not committed (a streaming title holds the small ones first) are left out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use arclab_formats::texture::Texture;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::core::Interface;

use crate::adapter;
use crate::resource::{self, ResourceDesc};
use crate::texture::{HostTexture, transition};

/// A texture the title fills, and what was last uploaded of it.
struct Watched {
    /// Its address and description words, as `keys` holds them.
    key: (u64, [u32; 14]),
    address: u64,
    layout: Texture,
    texture: Arc<HostTexture>,
    hash: Option<u64>,
    /// The committed bytes from its start, as last looked up, and at which check.
    have: u64,
    have_at: u64,
}

// SAFETY: the texture is free-threaded; the rest is plain data.
unsafe impl Send for Watched {}

struct Uploads {
    watched: Vec<Watched>,
    keys: std::collections::HashSet<(u64, [u32; 14])>,
    last: Option<Instant>,
    /// Upload memory and lists in flight, freed once the fence passes their value.
    in_flight: Vec<(
        u64,
        ID3D12Resource,
        ID3D12CommandAllocator,
        ID3D12GraphicsCommandList,
    )>,
    fence: Option<ID3D12Fence>,
    marks: u64,
}

// SAFETY: D3D12 objects, used under the mutex.
unsafe impl Send for Uploads {}

static UPLOADS: LazyLock<Mutex<Uploads>> = LazyLock::new(|| {
    Mutex::new(Uploads {
        watched: Vec::new(),
        keys: Default::default(),
        last: None,
        in_flight: Vec::new(),
        fence: None,
        marks: 0,
    })
});

/// Textures uploaded, bytes uploaded, and milliseconds spent hashing and detiling.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// What the checks cost over about two seconds, for the log: a movie's frames are brought up
/// here, on the thread that submits.
#[derive(Default)]
struct Costs {
    since: Option<Instant>,
    checks: u32,
    with_changes: u32,
    textures: u32,
    bytes: u64,
    micros: u64,
    longest_micros: u64,
    detiling_micros: u64,
    memory_micros: u64,
    largest: (u32, u32),
}

/// One check's costs: all of it, its detiling, making its upload memory, and what it uploaded.
fn note_check(
    all: Duration,
    detiling: Duration,
    memory: Duration,
    textures: u32,
    bytes: u64,
    largest: (u32, u32),
) {
    static COSTS: LazyLock<Mutex<Costs>> = LazyLock::new(Mutex::default);
    let mut c = COSTS.lock().unwrap_or_else(|e| e.into_inner());
    let since = *c.since.get_or_insert_with(Instant::now);
    c.checks += 1;
    c.with_changes += u32::from(textures > 0);
    c.textures += textures;
    c.bytes += bytes;
    c.micros += all.as_micros() as u64;
    c.longest_micros = c.longest_micros.max(all.as_micros() as u64);
    c.detiling_micros += detiling.as_micros() as u64;
    c.memory_micros += memory.as_micros() as u64;
    if largest.0 * largest.1 > c.largest.0 * c.largest.1 {
        c.largest = largest;
    }
    if since.elapsed() < Duration::from_secs(2) {
        return;
    }
    tracing::info!(
        checks = c.checks,
        with_changes = c.with_changes,
        textures = c.textures,
        megabytes = format_args!("{:.1}", c.bytes as f64 / 1e6),
        largest = format_args!("{}x{}", c.largest.0, c.largest.1),
        average_ms = format_args!("{:.2}", c.micros as f64 / 1000.0 / f64::from(c.checks)),
        longest_ms = format_args!("{:.1}", c.longest_micros as f64 / 1000.0),
        detiling_ms = c.detiling_micros / 1000,
        upload_memory_ms = c.memory_micros / 1000,
        watched = WATCHED[0].load(Ordering::Relaxed),
        without_memory = WATCHED[1].load(Ordering::Relaxed),
        seconds = format_args!("{:.1}", since.elapsed().as_secs_f64()),
        "the title's textures checked and brought up"
    );
    *c = Costs {
        since: Some(Instant::now()),
        ..Costs::default()
    };
}

/// The most upload memory one check takes: the story's loading changed 6.08 GB of textures
/// between two checks, and no upload buffer that big was made (measured).
const UPLOAD_BUDGET: u64 = 256 << 20;

/// The textures watched at the last check, and of those the ones with no committed memory left
/// (their title memory gone: what the B580 keeps of them is kept for nothing).
static WATCHED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Render target, depth, unordered access: uses that make a texture the card's to write.
const GPU_WRITES: u32 = 0x1 | 0x2 | 0x4;

/// Watches the title's texture at `address` described by `desc` (its B580 side `texture`), if
/// the title fills it itself.
pub fn watch(address: u64, desc: &ResourceDesc, texture: &Arc<HostTexture>) {
    if desc.flags & GPU_WRITES != 0 || address == 0 {
        return;
    }
    let Some(layout) = resource::texture_layout(desc) else {
        return;
    };
    let mut u = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    if !u.keys.insert((address, desc.words())) {
        return;
    }
    u.watched.push(Watched {
        key: (address, desc.words()),
        address,
        layout,
        texture: texture.clone(),
        hash: None,
        have: 0,
        have_at: 0,
    });
}

/// How many bytes from `address` are committed, up to `size`.
fn committed(address: u64, size: u64) -> u64 {
    let mut done = 0u64;
    while done < size {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of this process's memory into our own structure.
        let got = unsafe { VirtualQuery(Some((address + done) as *const _), &mut info, size_of_val(&info)) };
        if got == 0 || info.State != MEM_COMMIT {
            break;
        }
        done = (info.BaseAddress as u64 + info.RegionSize as u64 - address).min(size);
    }
    done
}

fn mix(h: u64, w: u64) -> u64 {
    (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(31)
}

/// A hash of `len` committed bytes at `address`: all of them up to 4 KiB, else 16 samples of
/// 256 bytes spread over them. (Measured: with 4 MiB of each texture hashed every 16 ms a run
/// went 8 times slower; with 256 KiB of each of 558 textures a check took 120 ms.) A texture
/// the title rewrites whole (a movie frame, a load) changes every sample.
fn hash(address: u64, len: u64) -> u64 {
    const WHOLE: u64 = 4 << 10;
    const SAMPLES: u64 = 16;
    const SAMPLE: u64 = 256;
    // For experiments: `ARCLAB_UPLOAD_HASH=whole` looks at every texture up to 16 MiB whole, so
    // that a change outside the samples (a glyph the title adds to its font texture) is seen,
    // at the cost of slower checks.
    static WHOLE_ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let whole_asked =
        *WHOLE_ASKED.get_or_init(|| std::env::var("ARCLAB_UPLOAD_HASH").is_ok_and(|v| v == "whole"));
    let words = |at: u64, n: u64, mut h: u64| {
        // SAFETY: committed memory of the title's, as the caller found it.
        let s = unsafe { std::slice::from_raw_parts(at as *const u64, (n / 8) as usize) };
        for &w in s {
            h = mix(h, w);
        }
        h
    };
    if len <= WHOLE || whole_asked && len <= 16 << 20 {
        return words(address, len / 8 * 8, len);
    }
    let mut h = len;
    for k in 0..SAMPLES {
        let at = (len - SAMPLE) * k / (SAMPLES - 1) / 8 * 8;
        h = words(address + at, SAMPLE, h);
    }
    h
}

/// Brings the watched textures that changed up to date, on `queue`, ahead of what is submitted
/// after; at most once every 16 ms.
pub fn refresh(queue: &ID3D12CommandQueue) {
    let mut u = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    if u.watched.is_empty() || u.last.is_some_and(|t| t.elapsed() < Duration::from_millis(33)) {
        return;
    }
    u.last = Some(Instant::now());
    let Ok(card) = adapter::host() else { return };
    // Title memory stays as it is while the textures are read: the title unmaps and remaps it
    // from other threads (its page mapping copies), and a texture unmapped under the check
    // faulted ArcLab (measured).
    arclab_system::xmem::unchanging(|| refresh_held(&mut u, queue, &card.device));
}

/// [`refresh`], with title memory held as it is.
fn refresh_held(u: &mut Uploads, queue: &ID3D12CommandQueue, device: &ID3D12Device) {
    // Textures retired since (`texture.rs`): the title placed others over their memory.
    if u.watched
        .iter()
        .any(|w| w.texture.retired.load(Ordering::Relaxed))
    {
        for w in u
            .watched
            .iter()
            .filter(|w| w.texture.retired.load(Ordering::Relaxed))
        {
            u.keys.remove(&w.key);
        }
        u.watched.retain(|w| !w.texture.retired.load(Ordering::Relaxed));
    }
    // Textures whose memory was unmapped or remapped since: what is committed is looked up
    // again for them now.
    let (moved, all_moved) = arclab_system::xmem::take_changed();
    // Upload memory the card is done with.
    if let Some(fence) = &u.fence {
        // SAFETY: a plain D3D12 call.
        let done = unsafe { fence.GetCompletedValue() };
        u.in_flight.retain(|(mark, ..)| *mark > done);
    }
    let started = Instant::now();
    static CHECK: AtomicU64 = AtomicU64::new(0);
    let check = CHECK.fetch_add(1, Ordering::Relaxed) + 1;
    let mut changed = Vec::new();
    let mut gone = 0u64;
    for (i, w) in u.watched.iter_mut().enumerate() {
        // What is committed changes seldom and costs a look-up per region of the texture's
        // memory (115 ms a check over 559 textures): looked up again every 64 checks, each
        // texture at a phase of its own, so that textures the title placed together are not
        // looked up together (measured: 250 ms every 64 checks with 16,000 textures watched).
        let size = w.layout.planes[0].layout.size;
        let touched = all_moved
            || moved
                .iter()
                .any(|&(a, b)| (a as u64) < w.address + size && w.address < b as u64);
        if touched || w.have_at == 0 || check - w.have_at >= 64 {
            let first = w.have_at == 0;
            w.have = committed(w.address, size);
            w.have_at = if first {
                check.saturating_sub((w.address >> 16) % 64).max(1)
            } else {
                check
            };
        }
        let have = w.have;
        if have < 8 {
            gone += 1;
            continue;
        }
        let h = hash(w.address, have);
        if w.hash != Some(h) {
            w.hash = Some(h);
            changed.push((i, have));
        }
    }
    WATCHED[0].store(u.watched.len() as u64, Ordering::Relaxed);
    WATCHED[1].store(gone, Ordering::Relaxed);
    static CHECKS: AtomicU64 = AtomicU64::new(0);
    let checks = CHECKS.fetch_add(1, Ordering::Relaxed) + 1;
    if checks.is_power_of_two() && checks >= 8 {
        tracing::info!(
            checks,
            watched = u.watched.len(),
            changed = changed.len(),
            hashing_micros = started.elapsed().as_micros() as u64,
            "the title's textures checked for changes"
        );
    }
    if changed.is_empty() {
        COUNTS[2].fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
        note_check(started.elapsed(), Duration::ZERO, Duration::ZERO, 0, 0, (0, 0));
        return;
    }
    // One upload buffer for all of them: each texture's subresources at their footprints.
    let mut plans = Vec::new();
    let mut total = 0u64;
    // Textures past this check's upload memory wait for the next check (forgotten hashes).
    let mut later = Vec::new();
    for &(i, have) in &changed {
        let w = &u.watched[i];
        // SAFETY: a plain D3D12 call.
        let desc = unsafe { w.texture.texture.GetDesc() };
        let subresources = u32::from(desc.MipLevels) * u32::from(desc.DepthOrArraySize.max(1));
        let subresources = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            u32::from(desc.MipLevels)
        } else {
            subresources
        };
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); subresources as usize];
        let mut size = 0u64;
        // SAFETY: arrays of the count asked for.
        unsafe {
            device.GetCopyableFootprints(
                &desc,
                0,
                subresources,
                total,
                Some(footprints.as_mut_ptr()),
                None,
                None,
                Some(&mut size),
            )
        };
        if !plans.is_empty() && total + size > UPLOAD_BUDGET {
            later.push(i);
            continue;
        }
        total = (total + size).next_multiple_of(512);
        plans.push((i, have, footprints, desc));
    }
    for i in later {
        u.watched[i].hash = None;
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_UPLOAD,
        ..Default::default()
    };
    let buffer_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut staging: Option<ID3D12Resource> = None;
    let memory_started = Instant::now();
    // SAFETY: plain D3D12 calls.
    let made = unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &buffer_desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut staging,
        )
    };
    let Some(staging) = made.ok().and(staging) else {
        tracing::warn!(bytes = total, "no upload memory for the title's textures");
        return;
    };
    crate::adapter::name(&staging, &format!("texture upload staging {total} bytes"));
    let memory = memory_started.elapsed();
    let mut at: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: the staging buffer, mapped while it is written.
    if unsafe { staging.Map(0, None, Some(&mut at)) }.is_err() {
        return;
    }
    // The list is of the queue's type (copies and these barriers run on every type).
    // SAFETY: plain D3D12 calls.
    let kind = unsafe { queue.GetDesc() }.Type;
    let Ok(allocator) = (unsafe { device.CreateCommandAllocator::<ID3D12CommandAllocator>(kind) }) else {
        return;
    };
    // SAFETY: a plain D3D12 call.
    let Ok(list) =
        (unsafe { device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(0, kind, &allocator, None) })
    else {
        return;
    };
    let mut uploaded = 0u64;
    let (mut textures, mut largest) = (0u32, (0u32, 0u32));
    let detiling_started = Instant::now();
    for (i, have, footprints, desc) in &plans {
        let w = &u.watched[*i];
        let plane = &w.layout.planes[0];
        let layout = &plane.layout;
        // SAFETY: committed memory of the title's, `have` bytes of it.
        let tiled = unsafe { std::slice::from_raw_parts(w.address as *const u8, *have as usize) };
        let mips = u32::from(desc.MipLevels);
        let three_d = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let slices = if three_d {
            1
        } else {
            u32::from(desc.DepthOrArraySize.max(1))
        };
        let mut barrier_done = false;
        for slice in 0..slices {
            for mip in 0..mips {
                // Only mips whose memory is all there.
                if layout.bytes_from(mip) > *have {
                    continue;
                }
                let sub = slice * mips + mip;
                let f = footprints[sub as usize];
                let rows = f
                    .Footprint
                    .Height
                    .div_ceil(if layout.desc.block > 1 { 4 } else { 1 }) as usize;
                let depth = f.Footprint.Depth as usize;
                let pitch = f.Footprint.RowPitch as usize;
                let len = pitch * rows * depth;
                // SAFETY: the staging buffer holds the footprints laid out by the runtime.
                let linear =
                    unsafe { std::slice::from_raw_parts_mut(at.cast::<u8>().add(f.Offset as usize), len) };
                if layout
                    .detile(tiled, mip, slice, linear, pitch, pitch * rows)
                    .is_err()
                {
                    continue;
                }
                if !barrier_done {
                    // SAFETY: a plain D3D12 call on our list.
                    unsafe {
                        list.ResourceBarrier(&[transition(
                            &w.texture.texture,
                            D3D12_RESOURCE_STATE_COMMON,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )])
                    };
                    barrier_done = true;
                }
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: borrowed for the call.
                    pResource: unsafe { std::mem::transmute_copy(&w.texture.texture) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: sub,
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: borrowed for the call.
                    pResource: unsafe { std::mem::transmute_copy(&staging) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: f },
                };
                // SAFETY: a plain D3D12 call with live resources.
                unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
                uploaded += len as u64;
            }
        }
        if barrier_done {
            // SAFETY: a plain D3D12 call on our list.
            unsafe {
                list.ResourceBarrier(&[transition(
                    &w.texture.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                )])
            };
            textures += 1;
            if w.texture.width as u32 * w.texture.height > largest.0 * largest.1 {
                largest = (w.texture.width as u32, w.texture.height);
            }
            let n = COUNTS[0].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::info!(
                    n,
                    address = format_args!("{:#x}", w.address),
                    width = w.texture.width,
                    height = w.texture.height,
                    format = w.texture.format.0,
                    "a texture the title fills uploaded to the B580"
                );
            }
        }
    }
    let detiling = detiling_started.elapsed();
    // SAFETY: the mapping ends; the list is closed and run on the title's queue.
    unsafe {
        staging.Unmap(0, None);
        if list.Close().is_err() {
            return;
        }
        queue.ExecuteCommandLists(&[list.cast::<ID3D12CommandList>().ok()]);
    }
    if u.fence.is_none() {
        // SAFETY: a plain D3D12 call.
        u.fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok();
    }
    u.marks += 1;
    let mark = u.marks;
    if let Some(fence) = &u.fence {
        // SAFETY: a plain D3D12 call.
        let _ = unsafe { queue.Signal(fence, mark) };
    }
    u.in_flight.push((mark, staging, allocator, list));
    COUNTS[1].fetch_add(uploaded, Ordering::Relaxed);
    COUNTS[2].fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
    note_check(started.elapsed(), detiling, memory, textures, uploaded, largest);
}

/// Textures uploaded, bytes uploaded, and milliseconds spent, so far.
pub fn counts() -> (u64, u64, u64) {
    (
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed),
    )
}
