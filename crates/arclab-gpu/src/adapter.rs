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
    D3D12_FEATURE_DATA_SHADER_MODEL, D3D12_FEATURE_SHADER_MODEL, D3D12CreateDevice, ID3D12Device,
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
