//! Showing the title's frames: its `PresentX` in the title's window.
//!
//! The title presents planes of resources (its frame, an overlay). ArcLab shows the first
//! plane's first resource: its B580 texture is copied into the back buffer of a flip-model
//! swap chain on the title's window, on the queue the title presented on, after the title's
//! own work there, and presented without waiting for the display (the title paces itself).
//! The swap chain is the texture's size; DXGI scales it to the window.

use std::sync::Mutex;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain3,
};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetPropW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, Interface, PCWSTR, w};

use crate::adapter;
use crate::texture::{HostTexture, transition};

/// Back buffers.
const BUFFERS: u32 = 3;

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u64,
    height: u32,
    format: DXGI_FORMAT,
    /// Per back buffer: the copy's allocator and list, and the fence value its last use
    /// reaches.
    frames: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
    fence: ID3D12Fence,
    marks: u64,
    event: HANDLE,
    /// The pass that puts a second plane over the first, made when one is presented.
    composer: Option<crate::compose::Composer>,
}

// SAFETY: D3D12 and DXGI objects used from one thread at a time (under the mutex).
unsafe impl Send for Presenter {}

static PRESENTER: Mutex<Option<Presenter>> = Mutex::new(None);

/// The title's window: a top-level window of this process that the services hooked when the
/// title made it (it carries their `arclab.wndproc` property), visible or not yet; a visible
/// one is preferred.
fn title_window() -> Option<HWND> {
    /// What the enumeration found: a visible window of the title's, else any of its.
    struct Found {
        visible: Option<HWND>,
        any: Option<HWND>,
    }
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut process = 0;
        // SAFETY: a window from the enumeration; `found` points at our `Found`.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process != GetCurrentProcessId() || GetPropW(hwnd, w!("arclab.wndproc")).is_invalid() {
                return true.into();
            }
            let found = &mut *(found.0 as *mut Found);
            found.any.get_or_insert(hwnd);
            if IsWindowVisible(hwnd).as_bool() {
                found.visible = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found = Found {
        visible: None,
        any: None,
    };
    // SAFETY: the callback writes only `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found.visible.or(found.any)
}

/// A swap chain format CopyResource can fill from a texture of `format`: the same, or its
/// family's plain one.
fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format.0 {
        28 | 29 => Some(DXGI_FORMAT(28)),
        87 | 91 => Some(DXGI_FORMAT(87)),
        24 => Some(DXGI_FORMAT(24)),
        10 => Some(DXGI_FORMAT(10)),
        _ => None,
    }
}

fn make(
    queue: &ID3D12CommandQueue,
    width: u64,
    height: u32,
    format: DXGI_FORMAT,
) -> windows::core::Result<Presenter> {
    let hwnd =
        title_window().ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    let card = adapter::host().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    // SAFETY: plain object creation for the title's window and our queue.
    unsafe {
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width as u32,
            Height: height,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: BUFFERS,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let swap_chain = factory
            .CreateSwapChainForHwnd(queue, hwnd, &desc, None, None)?
            .cast::<IDXGISwapChain3>()?;
        let mut frames = Vec::new();
        for _ in 0..BUFFERS {
            let allocator: ID3D12CommandAllocator = card
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                card.device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            frames.push((allocator, list, 0));
        }
        let fence: ID3D12Fence = card.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        tracing::info!(
            width,
            height,
            format = format.0,
            "presenting the title's frames in its window"
        );
        Ok(Presenter {
            swap_chain,
            width,
            height,
            format,
            frames,
            fence,
            marks: 0,
            event,
            composer: None,
        })
    }
}

/// Shows `texture` (the title's presented frame, its first plane) in the title's window, on
/// `queue`, with `over` (its second plane, the interface) put over it when there is one.
pub fn show(queue: &ID3D12CommandQueue, texture: &HostTexture, over: Option<&HostTexture>) {
    let Some(format) = swap_format(texture.format) else {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::warn!(
                format = texture.format.0,
                "a presented frame of a format no swap chain takes"
            )
        });
        return;
    };
    let mut slot = PRESENTER.lock().unwrap_or_else(|e| e.into_inner());
    let fits = slot
        .as_ref()
        .is_some_and(|p| p.width == texture.width && p.height == texture.height && p.format == format);
    if !fits {
        *slot = match make(queue, texture.width, texture.height, format) {
            Ok(p) => Some(p),
            Err(e) => {
                static TOLD: std::sync::Once = std::sync::Once::new();
                TOLD.call_once(|| tracing::error!(error = %e, "no swap chain for the title's window"));
                return;
            }
        };
    }
    let Some(p) = slot.as_mut() else { return };
    // SAFETY: plain D3D12 and DXGI calls on objects of ours.
    unsafe {
        let i = p.swap_chain.GetCurrentBackBufferIndex() as usize;
        let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(i as u32) else {
            return;
        };
        let (allocator, list, last) = &mut p.frames[i];
        // The card is done with this back buffer's last copy before its list is used again.
        if p.fence.GetCompletedValue() < *last && p.fence.SetEventOnCompletion(*last, p.event).is_ok() {
            WaitForSingleObject(p.event, INFINITE);
        }
        if allocator.Reset().is_err() || list.Reset(&*allocator, None).is_err() {
            return;
        }
        if let Some(over) = over
            && p.composer.is_none()
        {
            match adapter::host()
                .map_err(str::to_owned)
                .and_then(|card| crate::compose::Composer::make(&card.device, format, BUFFERS))
            {
                Ok(c) => {
                    tracing::info!(
                        over_width = over.width,
                        over_height = over.height,
                        "the title's second plane composed over its first"
                    );
                    p.composer = Some(c);
                }
                Err(e) => {
                    static TOLD: std::sync::Once = std::sync::Once::new();
                    TOLD.call_once(|| tracing::error!(error = %e, "no composition of the title's planes"));
                }
            }
        }
        if let (Some(over), Some(composer), Ok(card)) = (over, p.composer.as_mut(), adapter::host()) {
            composer.compose(
                &card.device,
                list,
                &back,
                i as u32,
                p.width as u32,
                p.height,
                texture,
                over,
            );
            if list.Close().is_err() {
                return;
            }
            queue.ExecuteCommandLists(&[list.cast::<ID3D12CommandList>().ok()]);
            p.marks += 1;
            if queue.Signal(&p.fence, p.marks).is_ok() {
                *last = p.marks;
            }
            let _ = p.swap_chain.Present(0, DXGI_PRESENT(0));
            show_rate(&p.swap_chain);
            capture_back(queue, &back, p.width as u32, p.height, format, p.marks);
            crate::adapter::report_memory(p.marks);
            return;
        }
        // (every list finds the title's textures in the common state and leaves them there)
        list.ResourceBarrier(&[
            transition(
                &texture.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
            transition(
                &back,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            ),
        ]);
        list.CopyResource(&back, &texture.texture);
        list.ResourceBarrier(&[
            transition(
                &texture.texture,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ),
            transition(
                &back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PRESENT,
            ),
        ]);
        if list.Close().is_err() {
            return;
        }
        queue.ExecuteCommandLists(&[list.cast::<ID3D12CommandList>().ok()]);
        p.marks += 1;
        if queue.Signal(&p.fence, p.marks).is_ok() {
            *last = p.marks;
        }
        let _ = p.swap_chain.Present(0, DXGI_PRESENT(0));
        show_rate(&p.swap_chain);
        capture(queue, texture, p.marks);
        crate::adapter::report_memory(p.marks);
    }
}

/// Presented frames between two captures.
const CAPTURE_EVERY: u64 = 150;

/// [`capture`] of a composed frame: the back buffer just presented, as the window shows it.
fn capture_back(
    queue: &ID3D12CommandQueue,
    back: &ID3D12Resource,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    n: u64,
) {
    if std::env::var_os("ARCLAB_CAPTURE").is_none() || !n.is_multiple_of(CAPTURE_EVERY) {
        return;
    }
    let shown = HostTexture::borrowed(back.clone(), format, u64::from(width), height);
    capture(queue, &shown, n);
}

/// For looking at what the B580 draws without the screen: with `ARCLAB_CAPTURE` naming a
/// folder (outside the repository: captures are never committed), every 150th presented frame
/// is read back and written there as `frame-<n>.bmp`, and the first targets the title draws
/// into as `frame-<n>-target-<k>.bmp`.
fn capture(queue: &ID3D12CommandQueue, texture: &HostTexture, n: u64) {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("ARCLAB_CAPTURE").map(Into::into)) else {
        return;
    };
    if !n.is_multiple_of(CAPTURE_EVERY) {
        return;
    }
    crate::list::sampled_statistics();
    capture_one(queue, texture, &dir.join(format!("frame-{n:05}.bmp")));
    let drawn = crate::list::DRAWN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for (k, t) in drawn.iter().enumerate() {
        capture_one(queue, t, &dir.join(format!("frame-{n:05}-target-{k}.bmp")));
    }
}

/// Reads `texture` back (8-bit RGBA or BGRA only) and writes it at `path` as a BMP.
fn capture_one(queue: &ID3D12CommandQueue, texture: &HostTexture, path: &std::path::Path) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    };
    if texture.format.0 != 28 && texture.format.0 != 87 {
        tracing::info!(format = texture.format.0, path = %path.display(), "a texture not captured: not 8-bit colour");
        return;
    }
    let Ok(card) = adapter::host() else { return };
    let device = &card.device;
    // SAFETY: plain D3D12 calls on objects of ours; the copy is waited for before it is read.
    unsafe {
        let desc = texture.texture.GetDesc();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let buffer_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        if device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &buffer_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
            .is_err()
        {
            return;
        }
        let Some(readback) = readback else { return };
        let Ok(allocator) =
            device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        else {
            return;
        };
        let Ok(list) = device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &allocator,
            None,
        ) else {
            return;
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&texture.texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&readback),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        list.ResourceBarrier(&[transition(
            &texture.texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.ResourceBarrier(&[transition(
            &texture.texture,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        if list.Close().is_err() {
            return;
        }
        queue.ExecuteCommandLists(&[list.cast::<ID3D12CommandList>().ok()]);
        let Ok(fence) = device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) else {
            return;
        };
        if queue.Signal(&fence, 1).is_err() || fence.SetEventOnCompletion(1, HANDLE::default()).is_err() {
            return;
        }
        let mut at: *mut core::ffi::c_void = std::ptr::null_mut();
        if readback.Map(0, None, Some(&mut at)).is_err() {
            return;
        }
        let (w, h) = (
            footprint.Footprint.Width as usize,
            footprint.Footprint.Height as usize,
        );
        let pitch = footprint.Footprint.RowPitch as usize;
        let bytes = std::slice::from_raw_parts(at.cast::<u8>(), total as usize);
        // A bottom-up 32-bit BMP: blue, green, red, alpha per pixel.
        let mut bmp = Vec::with_capacity(54 + w * h * 4);
        let size = (54 + w * h * 4) as u32;
        bmp.extend(b"BM");
        bmp.extend(size.to_le_bytes());
        bmp.extend([0u8; 4]);
        bmp.extend(54u32.to_le_bytes());
        bmp.extend(40u32.to_le_bytes());
        bmp.extend((w as i32).to_le_bytes());
        bmp.extend((h as i32).to_le_bytes());
        bmp.extend(1u16.to_le_bytes());
        bmp.extend(32u16.to_le_bytes());
        bmp.extend([0u8; 24]);
        let swap = texture.format.0 == 28;
        for y in (0..h).rev() {
            for x in 0..w {
                let p = &bytes[y * pitch + x * 4..y * pitch + x * 4 + 4];
                if swap {
                    bmp.extend([p[2], p[1], p[0], 255]);
                } else {
                    bmp.extend([p[0], p[1], p[2], 255]);
                }
            }
        }
        readback.Unmap(0, None);
        match std::fs::write(path, &bmp) {
            Ok(()) => tracing::info!(path = %path.display(), "a texture captured"),
            Err(e) => tracing::warn!(error = %e, "a texture not captured"),
        }
    }
}

/// The frame rate, counted where frames are presented, and shown in the title's window title
/// (`<title> | ArcLab 28 fps, 35.7 ms`) by a thread of ArcLab's once a second, and in the log
/// every ten seconds.
///
/// The present thread itself never touches the window: setting a window's text waits for the
/// thread that owns it, and that is the title's main thread, which may be waiting for the frame
/// being presented. Measured: `SetWindowTextW` here stopped every frame about 5 s into a run, and
/// the title's own watchdog ended it 30 s later.
fn show_rate(swap_chain: &IDXGISwapChain3) {
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    static FPS_TENTHS: AtomicU32 = AtomicU32::new(0);
    static WINDOW: AtomicUsize = AtomicUsize::new(0);
    struct Rate {
        since: std::time::Instant,
        frames: u32,
        /// The last present, and the longest time between two since `since`.
        last: std::time::Instant,
        longest: f64,
        told: u32,
    }
    static RATE: std::sync::Mutex<Option<Rate>> = std::sync::Mutex::new(None);
    let mut guard = RATE.lock().unwrap_or_else(|e| e.into_inner());
    let rate = guard.get_or_insert_with(|| {
        // SAFETY: a plain DXGI call.
        if let Ok(window) = unsafe { swap_chain.GetHwnd() } {
            WINDOW.store(window.0 as usize, Ordering::Relaxed);
            std::thread::Builder::new()
                .name("arclab frame rate".into())
                .spawn(|| show_in_title(&WINDOW, &FPS_TENTHS))
                .ok();
        }
        Rate {
            since: std::time::Instant::now(),
            frames: 0,
            last: std::time::Instant::now(),
            longest: 0.0,
            told: 0,
        }
    });
    rate.frames += 1;
    let now = std::time::Instant::now();
    rate.longest = rate
        .longest
        .max(now.duration_since(rate.last).as_secs_f64() * 1000.0);
    rate.last = now;
    let secs = rate.since.elapsed().as_secs_f64();
    if secs < 1.0 {
        return;
    }
    let fps = f64::from(rate.frames) / secs;
    FPS_TENTHS.store((fps * 10.0) as u32, Ordering::Relaxed);
    rate.told += 1;
    // Every other second: smooth or not shows in the longest frame against the average.
    if rate.told % 2 == 1 {
        tracing::info!(
            fps = format_args!("{fps:.1}"),
            longest_ms = format_args!("{:.1}", rate.longest),
            pipeline_wait_ms = crate::pipeline::take_waited_ms(),
            pipelines_waiting = crate::pipeline::waiting(),
            "frames a second"
        );
    }
    rate.since = std::time::Instant::now();
    rate.frames = 0;
    rate.longest = 0.0;
}

/// [`show_rate`]'s thread: the window's own text read once without a message
/// (`InternalGetWindowText`), then the rate set into it every second with a message that gives up
/// after 200 ms when the window's thread is busy.
fn show_in_title(window: &std::sync::atomic::AtomicUsize, fps_tenths: &std::sync::atomic::AtomicU32) {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        InternalGetWindowText, IsWindow, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_SETTEXT,
    };
    let hwnd = HWND(window.load(Ordering::Relaxed) as *mut _);
    let mut text = [0u16; 256];
    // SAFETY: reads the window's text from its window structure, sending nothing.
    let n = unsafe { InternalGetWindowText(hwnd, &mut text) } as usize;
    let title = String::from_utf16_lossy(&text[..n.min(text.len())]);
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        // SAFETY: a plain check of a window handle.
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return;
        }
        let fps = f64::from(fps_tenths.load(Ordering::Relaxed)) / 10.0;
        if fps <= 0.0 {
            continue;
        }
        let shown: Vec<u16> = format!("{title} | ArcLab {fps:.0} fps, {:.1} ms\0", 1000.0 / fps)
            .encode_utf16()
            .collect();
        let mut result = 0usize;
        // SAFETY: the text lives until the call returns; the call gives up after 200 ms.
        unsafe {
            let _ = SendMessageTimeoutW(
                hwnd,
                WM_SETTEXT,
                WPARAM(0),
                LPARAM(shown.as_ptr() as isize),
                SMTO_ABORTIFHUNG | SMTO_NORMAL,
                200,
                Some(&mut result),
            );
        }
    }
}
