//! The PC's graphics card: the Intel Arc B580, opened once, and what it can do.
//!
//! ArcLab is built for the B580 first: it picks the adapter whose name has "Arc" (or the
//! one `ARCLAB_ADAPTER` names), else the first hardware adapter the system prefers for
//! performance, and records the capabilities its design relies on: shader model 6.6 or
//! newer, the wave size (32 lanes on the B580), card memory the processor maps (Resizable
//! BAR, `GPUUploadHeapSupported`), mesh shaders and ray tracing.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_1;
use windows::Win32::Graphics::Direct3D12::{
    D3D_SHADER_MODEL_6_6, D3D_SHADER_MODEL_6_8, D3D12_FEATURE, D3D12_FEATURE_D3D12_OPTIONS,
    D3D12_FEATURE_D3D12_OPTIONS1, D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_D3D12_OPTIONS7,
    D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS1,
    D3D12_FEATURE_DATA_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS16,
    D3D12_FEATURE_DATA_SHADER_MODEL, D3D12_FEATURE_SHADER_MODEL, D3D12CreateDevice, D3D12GetDebugInterface,
    ID3D12Debug, ID3D12Device,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};

/// What ArcLab's design relies on, as the card reports it.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    pub shader_model: i32,
    pub wave_lanes: (u32, u32),
    pub resource_binding_tier: i32,
    pub tiled_resources_tier: i32,
    pub mesh_shader_tier: i32,
    pub raytracing_tier: i32,
    /// Card memory the processor maps (Resizable BAR).
    pub gpu_upload_heap: bool,
}

/// The opened card.
pub struct Host {
    pub device: ID3D12Device,
    pub adapter: IDXGIAdapter1,
    pub name: String,
    pub vram: usize,
    pub caps: Caps,
}

// SAFETY: D3D12 devices and DXGI adapters are free-threaded.
unsafe impl Sync for Host {}
// SAFETY: as above.
unsafe impl Send for Host {}

static HOST: OnceLock<Result<Host, String>> = OnceLock::new();

/// The card, opened on first use.
pub fn host() -> Result<&'static Host, &'static str> {
    HOST.get_or_init(open).as_ref().map_err(String::as_str)
}

/// Whether the Direct3D 12 debug layer is wanted (`ARCLAB_D3D12_DEBUG=1`): it explains what the
/// runtime refuses, at a cost on the processor.
pub fn debugging() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARCLAB_D3D12_DEBUG").is_ok_and(|v| v == "1"))
}

/// Presented frames between two reports of the card's memory ([`report_memory`]).
const MEMORY_EVERY: u64 = 150;

/// Every [`MEMORY_EVERY`]th presented frame, the card's memory as Windows counts it for this
/// process goes to the log: what ArcLab uses of the card's own memory and of the PC memory the
/// card reaches, and the budget Windows gives it of each (past a budget, Windows moves memory
/// out of the card or refuses more).
pub fn report_memory(frame: u64) {
    use windows::Win32::Graphics::Dxgi::{
        DXGI_MEMORY_SEGMENT_GROUP, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
    };
    use windows::core::Interface;
    const MIB: u64 = 1 << 20;
    if !frame.is_multiple_of(MEMORY_EVERY) {
        return;
    }
    let Ok(host) = host() else {
        return;
    };
    let Ok(adapter) = host.adapter.cast::<IDXGIAdapter3>() else {
        return;
    };
    let query = |group: DXGI_MEMORY_SEGMENT_GROUP| {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: `info` is a valid place for the answer.
        unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut info) }
            .ok()
            .map(|()| info)
    };
    let (Some(card), Some(pc)) = (
        query(DXGI_MEMORY_SEGMENT_GROUP_LOCAL),
        query(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL),
    ) else {
        return;
    };
    tracing::info!(
        frame,
        card_used_mib = card.CurrentUsage / MIB,
        card_budget_mib = card.Budget / MIB,
        pc_used_mib = pc.CurrentUsage / MIB,
        pc_budget_mib = pc.Budget / MIB,
        "the card's memory"
    );
}

/// Whether the card has been removed; the first time it is found so, what the runtime recorded
/// about it goes to the log (DRED: the reason, the page fault's address and the allocations
/// around it, and each command list's last operation).
pub fn removed() -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_AUTO_BREADCRUMB_OP, D3D12_DRED_ALLOCATION_NODE1, ID3D12DeviceRemovedExtendedData1,
    };
    use windows::core::Interface;
    let Ok(card) = host() else { return false };
    // SAFETY: a plain D3D12 call.
    let Err(reason) = (unsafe { card.device.GetDeviceRemovedReason() }) else {
        return false;
    };
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| {
        tracing::error!(reason = %reason, "the B580 was removed");
        let Ok(dred) = card.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            tracing::error!("no DRED data");
            return;
        };
        // SAFETY: the runtime's own lists, read while the device lives.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1() {
                tracing::error!(address = format_args!("{:#x}", fault.PageFaultVA), "the page fault");
                let names = |mut node: *const D3D12_DRED_ALLOCATION_NODE1, what: &str| {
                    let mut n = 0;
                    while let Some(a) = node.as_ref() {
                        let name = if a.ObjectNameA.is_null() {
                            String::new()
                        } else {
                            std::ffi::CStr::from_ptr(a.ObjectNameA.cast()).to_string_lossy().into_owned()
                        };
                        tracing::error!(what, kind = a.AllocationType.0, name, "an allocation by the fault");
                        node = a.pNext;
                        n += 1;
                        if n >= 8 {
                            break;
                        }
                    }
                };
                names(fault.pHeadExistingAllocationNode, "existing");
                names(fault.pHeadRecentFreedAllocationNode, "freed lately");
            }
            if let Ok(crumbs) = dred.GetAutoBreadcrumbsOutput1() {
                let mut node = crumbs.pHeadAutoBreadcrumbNode;
                let mut shown = 0;
                while let Some(b) = node.as_ref() {
                    let done = if b.pLastBreadcrumbValue.is_null() { 0 } else { *b.pLastBreadcrumbValue };
                    if done < b.BreadcrumbCount && shown < 6 {
                        let ops = std::slice::from_raw_parts(b.pCommandHistory, b.BreadcrumbCount as usize);
                        let at = done as usize;
                        let around: Vec<i32> = ops[at.saturating_sub(3)..(at + 2).min(ops.len())]
                            .iter()
                            .map(|o: &D3D12_AUTO_BREADCRUMB_OP| o.0)
                            .collect();
                        tracing::error!(
                            done,
                            of = b.BreadcrumbCount,
                            ops_around = ?around,
                            "a command list the card had not finished (operation numbers: D3D12_AUTO_BREADCRUMB_OP)"
                        );
                        shown += 1;
                    }
                    node = b.pNext;
                }
            }
        }
    });
    true
}

/// The debug layer's messages since the last call, joined (empty without the layer).
pub fn messages() -> String {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MESSAGE, ID3D12InfoQueue};
    use windows::core::Interface;
    let Ok(card) = host() else {
        return String::new();
    };
    let Ok(queue) = card.device.cast::<ID3D12InfoQueue>() else {
        return String::new();
    };
    let mut text = String::new();
    // SAFETY: each message is read into a buffer of the size the queue asks for, aligned for
    // the message header.
    unsafe {
        for i in 0..queue.GetNumStoredMessages() {
            let mut len = 0usize;
            let _ = queue.GetMessage(i, None, &mut len);
            let mut buffer = vec![0u64; len.div_ceil(8)];
            let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if queue.GetMessage(i, Some(message), &mut len).is_ok() {
                let m = &*message;
                let bytes =
                    std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                if !text.is_empty() {
                    text.push_str(" | ");
                }
                text.push_str(&String::from_utf8_lossy(bytes));
            }
        }
        queue.ClearStoredMessages();
    }
    text
}

fn feature<T>(device: &ID3D12Device, feature: D3D12_FEATURE, mut data: T) -> Option<T> {
    // SAFETY: `data` is the structure this feature fills, of its size.
    unsafe { device.CheckFeatureSupport(feature, (&raw mut data).cast(), size_of::<T>() as u32) }.ok()?;
    Some(data)
}

fn open() -> Result<Host, String> {
    // SAFETY: plain DXGI and D3D12 calls with valid outputs.
    unsafe {
        let factory: IDXGIFactory6 =
            CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(|e| format!("no DXGI factory: {e}"))?;
        let wanted = std::env::var("ARCLAB_ADAPTER")
            .unwrap_or_else(|_| "Arc".into())
            .to_ascii_lowercase();
        let mut found: Vec<(IDXGIAdapter1, String, usize)> = Vec::new();
        for i in 0.. {
            let Ok(adapter) =
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len]);
            found.push((adapter, name, desc.DedicatedVideoMemory));
        }
        if found.is_empty() {
            return Err("no hardware graphics adapter".into());
        }
        let pick = found
            .iter()
            .position(|(_, name, _)| name.to_ascii_lowercase().contains(&wanted))
            .unwrap_or(0);
        let (adapter, name, vram) = found.swap_remove(pick);
        // What the runtime records for a device removal (DRED): the page fault's address and the
        // allocations around it, and how far each command list got.
        {
            use windows::Win32::Graphics::Direct3D12::{
                D3D12_DRED_ENABLEMENT_FORCED_ON, ID3D12DeviceRemovedExtendedDataSettings,
            };
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(d) = dred
            {
                d.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                d.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
            }
        }
        if debugging() {
            let mut debug: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut debug) {
                Ok(()) => {
                    if let Some(d) = debug {
                        d.EnableDebugLayer();
                        tracing::info!("the Direct3D 12 debug layer is on (ARCLAB_D3D12_DEBUG)");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "no Direct3D 12 debug layer"),
            }
        }
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_1, &mut device)
            .map_err(|e| format!("no Direct3D 12 device on {name}: {e}"))?;
        let device = device.ok_or("no Direct3D 12 device")?;
        let shader_model = feature(
            &device,
            D3D12_FEATURE_SHADER_MODEL,
            D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_8,
            },
        )
        .map_or(0, |d| d.HighestShaderModel.0);
        let options = feature(
            &device,
            D3D12_FEATURE_D3D12_OPTIONS,
            D3D12_FEATURE_DATA_D3D12_OPTIONS::default(),
        )
        .unwrap_or_default();
        let options1 = feature(
            &device,
            D3D12_FEATURE_D3D12_OPTIONS1,
            D3D12_FEATURE_DATA_D3D12_OPTIONS1::default(),
        )
        .unwrap_or_default();
        let options5 = feature(
            &device,
            D3D12_FEATURE_D3D12_OPTIONS5,
            D3D12_FEATURE_DATA_D3D12_OPTIONS5::default(),
        )
        .unwrap_or_default();
        let options7 = feature(
            &device,
            D3D12_FEATURE_D3D12_OPTIONS7,
            D3D12_FEATURE_DATA_D3D12_OPTIONS7::default(),
        )
        .unwrap_or_default();
        let options16 = feature(
            &device,
            D3D12_FEATURE_D3D12_OPTIONS16,
            D3D12_FEATURE_DATA_D3D12_OPTIONS16::default(),
        )
        .unwrap_or_default();
        let caps = Caps {
            shader_model,
            wave_lanes: (options1.WaveLaneCountMin, options1.WaveLaneCountMax),
            resource_binding_tier: options.ResourceBindingTier.0,
            tiled_resources_tier: options.TiledResourcesTier.0,
            mesh_shader_tier: options7.MeshShaderTier.0,
            raytracing_tier: options5.RaytracingTier.0,
            gpu_upload_heap: options16.GPUUploadHeapSupported.as_bool(),
        };
        tracing::info!(
            adapter = name,
            vram_mb = vram >> 20,
            shader_model = format_args!("{:#x}", caps.shader_model),
            waves = format_args!("{}-{}", caps.wave_lanes.0, caps.wave_lanes.1),
            binding_tier = caps.resource_binding_tier,
            tiled_tier = caps.tiled_resources_tier,
            mesh_tier = caps.mesh_shader_tier,
            raytracing_tier = caps.raytracing_tier,
            resizable_bar = caps.gpu_upload_heap,
            "the graphics card"
        );
        if caps.shader_model < D3D_SHADER_MODEL_6_6.0 {
            return Err(format!(
                "{name} reports shader model {:#x}; the translator needs 6.6",
                caps.shader_model
            ));
        }
        Ok(Host {
            device,
            adapter,
            name,
            vram,
            caps,
        })
    }
}
