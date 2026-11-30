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
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT, ID3D12CommandAllocator,
    ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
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
        })
    }
}

/// Shows `texture` (the title's presented frame) in the title's window, on `queue`.
pub fn show(queue: &ID3D12CommandQueue, texture: &HostTexture) {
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
        texture.to_state(list, D3D12_RESOURCE_STATE_COPY_SOURCE);
        list.ResourceBarrier(&[transition(
            &back,
            D3D12_RESOURCE_STATE_PRESENT,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        list.CopyResource(&back, &texture.texture);
        list.ResourceBarrier(&[transition(
            &back,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_PRESENT,
        )]);
        if list.Close().is_err() {
            return;
        }
        queue.ExecuteCommandLists(&[list.cast::<ID3D12CommandList>().ok()]);
        p.marks += 1;
        if queue.Signal(&p.fence, p.marks).is_ok() {
            *last = p.marks;
        }
        let _ = p.swap_chain.Present(0, DXGI_PRESENT(0));
    }
}
