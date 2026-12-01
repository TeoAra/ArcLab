//! Pipelines: the title's shader programs and fixed-function state, as B580 pipelines.
//!
//! The title makes its pipelines through four device methods: 0x2b0 (a pipeline state stream,
//! as `ID3D12Device2::CreatePipelineState`), 0x1f0 (the console's compute pipeline), and 0x1c8
//! and 0x218, whose descriptions are not known yet. Its ray-tracing structure builder
//! (`XboxBvhBuilder.dll`) makes its compute pipelines through 0x1f0 too, and throws if one
//! fails.
//!
//! A pipeline keeps the title's shader code (the console GPU's, in a DXBC-style container) and
//! the rest of its state, read from the stream while the title's pointers live. The B580's
//! pipeline is made the first time a command uses it: the title makes tens of thousands and
//! draws with a few dozen at a time. Its shaders are translated to DXIL (`translate.rs`) and
//! bound under a root signature of ArcLab's that the translation defines (`arclab-shader`'s
//! binding scheme): per stage one block of root constants for the console's user data, root
//! views for the title's root views, static samplers for the immediate samplers, and heaps
//! the shaders index directly.

use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use arclab_shader::emit::{HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE, UserData};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8_SINT, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R8G8_SINT, DXGI_FORMAT_R8G8_UINT,
    DXGI_FORMAT_R8G8B8A8_SINT, DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R10G10B10A2_UINT, DXGI_FORMAT_R16_SINT,
    DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16G16_SINT, DXGI_FORMAT_R16G16_UINT, DXGI_FORMAT_R16G16B16A16_SINT,
    DXGI_FORMAT_R16G16B16A16_UINT, DXGI_FORMAT_R32_SINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_SINT,
    DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G32B32_SINT, DXGI_FORMAT_R32G32B32_UINT,
    DXGI_FORMAT_R32G32B32A32_SINT, DXGI_FORMAT_R32G32B32A32_UINT, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, PCSTR};

use crate::object::{
    self, BASE_IIDS, E_INVALIDARG, E_NOTIMPL, HRESULT, Iid, Object, PAGEABLE_IIDS, PIPELINE, Table, This,
    iid_of, missing_table,
};
use crate::{adapter, device, translate};

/// `ID3D12PipelineState`.
const PIPELINE_IID: Iid = iid_of(ID3D12PipelineState::IID);

fn answers(iid: &Iid) -> bool {
    *iid == PIPELINE_IID || PAGEABLE_IIDS.contains(iid) || BASE_IIDS.contains(iid)
}

/// `D3D12_SHADER_BYTECODE`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Bytecode {
    pub code: *const u8,
    pub size: usize,
}

/// One of a pipeline's shaders: its stage and the title's code.
pub struct Shader {
    pub stage: &'static str,
    pub code: Box<[u8]>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} bytes)", self.stage, self.code.len())
    }
}

fn copy(stage: &'static str, b: &Bytecode) -> Option<Shader> {
    if b.code.is_null() || b.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    let code = unsafe { std::slice::from_raw_parts(b.code, b.size) }.into();
    Some(Shader { stage, code })
}

/// The title's format number as the PC's: the console numbers three depth formats of its own
/// (the VIctory projects' notes); the rest are the PC's.
pub fn pc_format(format: u32) -> u32 {
    match format {
        118 => 45,
        119 => 46,
        120 => 47,
        other => other,
    }
}

/// A graphics pipeline's state other than its shaders, read from the title's stream when it
/// makes the pipeline. Subobjects the stream leaves out keep Direct3D 12's defaults.
pub struct GraphicsState {
    pub blend: D3D12_BLEND_DESC,
    pub sample_mask: u32,
    pub rasterizer: D3D12_RASTERIZER_DESC,
    pub depth: D3D12_DEPTH_STENCIL_DESC,
    pub depth_bounds: bool,
    /// Input elements, each with its semantic name owned.
    pub inputs: Vec<(CString, D3D12_INPUT_ELEMENT_DESC)>,
    pub strip_cut: i32,
    pub topology: i32,
    pub targets: D3D12_RT_FORMAT_ARRAY,
    pub depth_format: u32,
    pub samples: DXGI_SAMPLE_DESC,
}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            strip_cut: 0,
            topology: 0,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: 0,
            samples: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        }
    }
}

impl GraphicsState {
    /// Takes in one subobject of a stream: its type, then its data at +4 (+8 for those holding
    /// pointers), as the PC lays them out.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, while the title's pointers in it live.
    unsafe fn read(&mut self, kind: u32, at: *const u8) {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned(),
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return;
                    }
                    let elements =
                        std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                    self.inputs = elements
                        .iter()
                        .map(|e| {
                            let name = if e.SemanticName.0.is_null() {
                                CString::default()
                            } else {
                                CStr::from_ptr(e.SemanticName.0.cast()).to_owned()
                            };
                            let element = D3D12_INPUT_ELEMENT_DESC {
                                Format: DXGI_FORMAT(pc_format(e.Format.0 as u32) as i32),
                                ..*e
                            };
                            (name, element)
                        })
                        .collect();
                }
                13 => self.strip_cut = data.cast::<i32>().read_unaligned(),
                14 => self.topology = data.cast::<i32>().read_unaligned(),
                15 => self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned(),
                16 => self.depth_format = data.cast::<u32>().read_unaligned(),
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => {}
            }
        }
    }
}

/// A console pipeline.
#[repr(C)]
pub struct Pipeline {
    object: Object,
    /// What the title's inlined code reads of a pipeline (the console's precompiled packet):
    /// zeros, so that it takes the table's methods (the VIctory projects' notes).
    packet: [u64; 8],
    pub shaders: Vec<Shader>,
    /// A graphics pipeline's state, from its stream.
    pub state: Option<GraphicsState>,
    /// The B580's pipeline, made on first use, or why there is none.
    host: OnceLock<Result<Arc<HostPipeline>, Arc<str>>>,
}

/// Pipelines made, by kind (compute, stream), for the log.
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn hand_out(
    kind: usize,
    shaders: Vec<Shader>,
    state: Option<GraphicsState>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let n = MADE[kind].fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 4 || n.is_power_of_two() {
        tracing::info!(
            kind = ["compute", "stream"][kind],
            n,
            ?shaders,
            "a title pipeline"
        );
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        shaders,
        state,
        host: OnceLock::new(),
    });
    object::hand_out(PIPELINE, pipeline, iid, out, answers)
}

/// `D3D12_COMPUTE_PIPELINE_STATE_DESC`: the root signature, the shader, then nodes, a cached
/// pipeline and flags (not used).
#[repr(C)]
pub struct ComputeDesc {
    pub root: This,
    pub shader: Bytecode,
}

/// Device method `CreateComputePipelineState(desc, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_compute(
    _device: This,
    desc: *const ComputeDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        0,
        copy("compute", &desc.shader).into_iter().collect(),
        None,
        iid,
        out,
    )
}

/// The console's device method 0x1f0, `(desc, extension count, extensions, iid, out)`: the PC's
/// compute description and console extensions (shader settings; the VIctory projects' notes).
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_compute_x(
    device: This,
    desc: *const ComputeDesc,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: as the title passes it.
    unsafe { create_compute(device, desc, iid, out) }
}

/// `D3D12_PIPELINE_STATE_STREAM_DESC`: the stream's size and bytes.
#[repr(C)]
pub struct StreamDesc {
    pub size: usize,
    pub stream: *const u8,
}

/// A stream subobject type's size (its type field included, padded to 8 bytes), and the stage
/// it is if it is a shader. The console numbers amplification and mesh shaders 23 and 24 (the
/// PC 24 and 25); the sizes are the PC structures' (the VIctory projects' notes).
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// The console's device method 0x2b0, `CreatePipelineState(stream desc, iid, out)`: the
/// stream's shaders and state, read while its pointers live.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_stream(
    _device: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() || desc.size == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `size` bytes of stream.
    let bytes = unsafe { std::slice::from_raw_parts(desc.stream, desc.size) };
    let mut shaders = Vec::new();
    let mut state = GraphicsState::default();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let kind = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "a pipeline stream subobject of a type not sized yet: the rest is left out"
            );
            break;
        };
        if at + size > bytes.len() {
            break;
        }
        match stage {
            Some(stage) => {
                // SAFETY: the subobject's bytecode, after its 8-byte type field.
                let b = unsafe { (bytes.as_ptr().add(at + 8) as *const Bytecode).read_unaligned() };
                shaders.extend(copy(stage, &b));
            }
            // SAFETY: a whole subobject of the title's, read during its call.
            None => unsafe { state.read(kind, bytes.as_ptr().add(at)) },
        }
        at += size;
    }
    let compute = shaders.iter().any(|s| s.stage == "compute");
    hand_out(1, shaders, (!compute).then_some(state), iid, out)
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(PIPELINE, this, iid, out, answers)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

static FUNCTIONS: Table = {
    let mut t = missing_table!(PIPELINE);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t
};

/// How many calls of 0x1c8 and 0x218 the title made.
static NOT_KNOWN: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// How many of each the log describes.
const DESCRIBED: u32 = 3;

/// The console's device methods 0x1c8 and 0x218: `(desc, iid, out)`, asking for
/// `ID3D12PipelineState`. What their descriptions hold is not known: the VIctory projects
/// never wrote them, and the title goes without a pipeline that fails here and draws
/// nothing with it (their notes). They fail with no object; the log counts them and shows
/// the first descriptions' words, so that the methods can be written. On a run of this
/// title, 0x1c8 is called 327 times at start-up and 0x218 nine.
pub(crate) extern "system" fn not_known<const SLOT: usize>(
    _device: This,
    desc: *const [u64; 16],
    _iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let n = NOT_KNOWN[usize::from(SLOT == 0x218)].fetch_add(1, Ordering::Relaxed) + 1;
    // SAFETY: the title's out pointer (null is tolerated).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = std::ptr::null();
    }
    if n <= DESCRIBED {
        // SAFETY: the title's description, which its own call reads (at least as long).
        let words = unsafe { desc.as_ref() };
        tracing::warn!(
            slot = format_args!("{SLOT:#x}"),
            n,
            words = format_args!("{words:x?}"),
            "a pipeline method whose description is not known: the title goes without this pipeline"
        );
    }
    E_NOTIMPL
}

/// How many pipelines of the kinds not known the title asked for: 0x1c8's, 0x218's.
pub fn not_known_calls() -> [u32; 2] {
    [
        NOT_KNOWN[0].load(Ordering::Relaxed),
        NOT_KNOWN[1].load(Ordering::Relaxed),
    ]
}

// The B580's side.

/// What one stage of a B580 pipeline reads as user data: root parameter k of the root
/// signature is stage k's block of `dwords` root constants.
pub struct StageData {
    pub dwords: u32,
    pub user: Vec<UserData>,
}

/// Root view kinds.
pub const ROOT_CBV: u8 = 0;
pub const ROOT_SRV: u8 = 1;
pub const ROOT_UAV: u8 = 2;

/// A title pipeline as the B580's.
pub struct HostPipeline {
    pub pso: ID3D12PipelineState,
    pub root: ID3D12RootSignature,
    pub compute: bool,
    pub stages: Vec<StageData>,
    /// Root views after the stages' blocks: (root parameter, the title's root parameter,
    /// [`ROOT_CBV`], [`ROOT_SRV`] or [`ROOT_UAV`]).
    pub views: Vec<(u32, u8, u8)>,
    /// `D3D12_PRIMITIVE_TOPOLOGY_TYPE`.
    pub topology_type: i32,
    /// The vertex buffer slots the input layout reads, as bits.
    pub vertex_slots: u32,
    /// A pipeline of the console's rectangle lists (topology type 19): drawn as triangle
    /// lists through the translator's rectangle stage.
    pub rects: bool,
}

// SAFETY: D3D12 objects are free-threaded; the rest is plain data.
unsafe impl Send for HostPipeline {}
// SAFETY: as above.
unsafe impl Sync for HostPipeline {}

/// Pipelines the B580 made, refused, and the reasons of the refusals by count.
static HOST_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static REFUSALS: LazyLock<Mutex<std::collections::HashMap<String, u64>>> = LazyLock::new(Default::default);

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes its pipelines where pipelines go.
    unsafe { &*this.cast::<Pipeline>() }
}

/// The B580's pipeline for the title's `this`, made on first use; `None` (once in the log by
/// reason) when it cannot be made.
pub(crate) fn host(this: This) -> Option<Arc<HostPipeline>> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    p.host
        .get_or_init(|| {
            let made = build(p);
            match &made {
                Ok(h) => {
                    let n = HOST_COUNTS[0].fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 8 || n.is_power_of_two() {
                        tracing::info!(
                            n,
                            compute = h.compute,
                            stages = h.stages.len(),
                            views = h.views.len(),
                            "a B580 pipeline made"
                        );
                    }
                }
                Err(e) => {
                    HOST_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                    let reason: String = e.chars().take(160).collect();
                    let mut r = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
                    let n = r.entry(reason.clone()).or_insert(0);
                    *n += 1;
                    if *n == 1 || n.is_power_of_two() {
                        tracing::warn!(times = *n, shaders = ?p.shaders, reason = %e, "no B580 pipeline");
                    }
                }
            }
            made.map(Arc::new).map_err(Arc::from)
        })
        .as_ref()
        .ok()
        .cloned()
}

/// B580 pipelines made and refused so far.
pub fn host_counts() -> (u64, u64) {
    (
        HOST_COUNTS[0].load(Ordering::Relaxed),
        HOST_COUNTS[1].load(Ordering::Relaxed),
    )
}

fn bytecode(dxil: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE {
        pShaderBytecode: dxil.as_ptr().cast(),
        BytecodeLength: dxil.len(),
    }
}

/// Integer render target formats: Direct3D 12 does not blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    [
        DXGI_FORMAT_R32G32B32A32_UINT,
        DXGI_FORMAT_R32G32B32A32_SINT,
        DXGI_FORMAT_R32G32B32_UINT,
        DXGI_FORMAT_R32G32B32_SINT,
        DXGI_FORMAT_R16G16B16A16_UINT,
        DXGI_FORMAT_R16G16B16A16_SINT,
        DXGI_FORMAT_R32G32_UINT,
        DXGI_FORMAT_R32G32_SINT,
        DXGI_FORMAT_R10G10B10A2_UINT,
        DXGI_FORMAT_R8G8B8A8_UINT,
        DXGI_FORMAT_R8G8B8A8_SINT,
        DXGI_FORMAT_R16G16_UINT,
        DXGI_FORMAT_R16G16_SINT,
        DXGI_FORMAT_R32_UINT,
        DXGI_FORMAT_R32_SINT,
        DXGI_FORMAT_R8G8_UINT,
        DXGI_FORMAT_R8G8_SINT,
        DXGI_FORMAT_R16_UINT,
        DXGI_FORMAT_R16_SINT,
        DXGI_FORMAT_R8_UINT,
        DXGI_FORMAT_R8_SINT,
    ]
    .contains(&f)
}

/// The title's blend state with blending off on integer targets: the console ignores it
/// there, Direct3D 12 refuses the pipeline.
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |i: usize| {
        blend.RenderTarget[if per_target { i } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..count).any(|i| integer_format(targets.RTFormats[i]) && blends(i)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for i in 0..count {
        if integer_format(targets.RTFormats[i]) {
            host.RenderTarget[i].BlendEnable = false.into();
        }
    }
    host
}

/// Root signatures by their serialized bytes: pipelines share them.
static ROOTS: LazyLock<Mutex<std::collections::HashMap<Vec<u8>, ID3D12RootSignature>>> =
    LazyLock::new(Default::default);

/// Whether the card filters anisotropically with point mips (a static sampler's filter
/// depends on it).
fn aniso_point_mip(device: &ID3D12Device) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
        // SAFETY: the structure of the size asked for.
        let asked = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS19,
                (&raw mut o).cast(),
                size_of_val(&o) as u32,
            )
        };
        asked.is_ok() && o.AnisoFilterWithPointMipSupported.as_bool()
    })
}

/// A root signature, what each stage reads as user data, and its root views.
type Rooted = (ID3D12RootSignature, Vec<StageData>, Vec<(u32, u8, u8)>);

/// The root signature translated shaders expect (`arclab-shader`'s binding scheme): stage
/// k's user data as root parameter k, root views after them, immediate samplers as static
/// samplers per stage, heaps indexed directly.
fn root_signature(
    device: &ID3D12Device,
    stages: &[(&HostShader, D3D12_SHADER_VISIBILITY)],
    graphics: bool,
) -> Result<Rooted, String> {
    let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
    let mut data = Vec::new();
    let mut size = 0;
    for &(s, visibility) in stages {
        let dwords = s.user_data_dwords().max(1);
        size += dwords;
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: USER_DATA_SPACE,
                    Num32BitValues: dwords,
                },
            },
            ShaderVisibility: visibility,
        });
        data.push(StageData {
            dwords,
            user: s.user_data.clone(),
        });
    }
    let mut kinds: Vec<(u8, u8)> = stages
        .iter()
        .flat_map(|(s, _)| {
            let cbvs = s.root_cbvs.iter().map(|&r| (r, ROOT_CBV));
            let srvs = s.root_srvs.iter().map(|&r| (r, ROOT_SRV));
            cbvs.chain(srvs).chain(s.root_uavs.iter().map(|&r| (r, ROOT_UAV)))
        })
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    let mut views = Vec::new();
    for (slot, kind) in kinds {
        views.push((params.len() as u32, slot, kind));
        size += 2;
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: match kind {
                ROOT_SRV => D3D12_ROOT_PARAMETER_TYPE_SRV,
                ROOT_UAV => D3D12_ROOT_PARAMETER_TYPE_UAV,
                _ => D3D12_ROOT_PARAMETER_TYPE_CBV,
            },
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: u32::from(slot),
                    RegisterSpace: ROOT_CBV_SPACE,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    if size > 64 {
        return Err(format!(
            "a root signature of {size} dwords (64 at most): user data as a constant buffer is not written yet"
        ));
    }
    let point_mip = aniso_point_mip(device);
    let mut samplers = Vec::new();
    for &(s, visibility) in stages {
        for (n, d) in s.static_samplers.iter().enumerate() {
            let [u, v, w] = d.address.map(|a| D3D12_TEXTURE_ADDRESS_MODE(a as i32));
            samplers.push(D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER(d.filter_for_host(point_mip) as i32),
                AddressU: u,
                AddressV: v,
                AddressW: w,
                MipLODBias: d.mip_lod_bias,
                MaxAnisotropy: d.max_anisotropy,
                ComparisonFunc: D3D12_COMPARISON_FUNC(d.comparison as i32),
                BorderColor: D3D12_STATIC_BORDER_COLOR(d.border as i32),
                MinLOD: d.min_lod,
                MaxLOD: d.max_lod,
                ShaderRegister: n as u32,
                RegisterSpace: SAMPLER_SPACE,
                ShaderVisibility: visibility,
            });
        }
    }
    let mut flags = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    if graphics {
        flags |= D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;
    }
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: flags,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read while it lives.
    let bytes = unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            let why = error
                .map(|b| {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        b.GetBufferPointer().cast::<u8>(),
                        b.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            return Err(format!("the root signature was not serialized: {e} {why}"));
        }
        let blob = blob.ok_or("no root signature blob")?;
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
    };
    let mut roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = roots.get(&bytes) {
        return Ok((r.clone(), data, views));
    }
    // SAFETY: a plain D3D12 call with the blob just serialized.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &bytes) }
        .map_err(|e| format!("the card refused the root signature: {e} {}", adapter::messages()))?;
    roots.insert(bytes, root.clone());
    Ok((root, data, views))
}

/// Makes the B580's pipeline for `p`.
fn build(p: &Pipeline) -> Result<HostPipeline, String> {
    let card = adapter::host().map_err(str::to_owned)?;
    let device = &card.device;
    let find = |stage: &str| p.shaders.iter().find(|s| s.stage == stage);
    if let Some(cs) = find("compute") {
        let cs = translate::shader(&cs.code).map_err(|e| format!("compute shader: {e}"))?;
        let (root, stages, views) = root_signature(device, &[(&cs, D3D12_SHADER_VISIBILITY_ALL)], false)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: bytecode(&cs.dxil),
            ..Default::default()
        };
        // SAFETY: the description points at live data.
        let pso = unsafe { device.CreateComputePipelineState(&desc) }
            .map_err(|e| format!("the card refused a compute pipeline: {e} {}", adapter::messages()))?;
        return Ok(HostPipeline {
            pso,
            root,
            compute: true,
            stages,
            views,
            topology_type: 0,
            vertex_slots: 0,
            rects: false,
        });
    }
    if let Some(other) = p.shaders.iter().find(|s| !matches!(s.stage, "vertex" | "pixel")) {
        return Err(format!(
            "a pipeline with a {} stage (not written yet)",
            other.stage
        ));
    }
    let state = p.state.as_ref().ok_or("a graphics pipeline without its state")?;
    let vs = find("vertex").ok_or("a graphics pipeline without a vertex shader")?;
    let vs = translate::shader(&vs.code).map_err(|e| format!("vertex shader: {e}"))?;
    let ps = find("pixel")
        .map(|s| translate::shader(&s.code))
        .transpose()
        .map_err(|e| format!("pixel shader: {e}"))?;
    let mut stages: Vec<(&HostShader, D3D12_SHADER_VISIBILITY)> = vec![(&vs, D3D12_SHADER_VISIBILITY_VERTEX)];
    if let Some(ps) = &ps {
        stages.push((ps, D3D12_SHADER_VISIBILITY_PIXEL));
    }
    let (root, data, views) = root_signature(device, &stages, true)?;
    let layout: Vec<D3D12_INPUT_ELEMENT_DESC> = state
        .inputs
        .iter()
        .map(|(name, e)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            ..*e
        })
        .collect();
    let vertex_slots = state
        .inputs
        .iter()
        .fold(0u32, |bits, (_, e)| bits | 1 << (e.InputSlot & 31));
    let mut targets = state.targets;
    for f in &mut targets.RTFormats {
        f.0 = crate::texture::target_format(pc_format(f.0 as u32)) as i32;
    }
    // The console's rectangle lists (pipeline topology type 19): three corners of a
    // screen-aligned rectangle a draw, which the console fills whole. The PC has no such
    // topology: they are drawn as triangle lists through the translator's geometry shader,
    // which completes each rectangle (`arclab_shader::emit::rect_list_gs`).
    let rects = state.topology == 19;
    let gs = if rects {
        let ps_dxil = ps.as_ref().map(|p| p.dxil.as_slice());
        Some(
            arclab_shader::emit::rect_list_gs(&vs.dxil, ps_dxil)
                .map_err(|e| format!("the rectangle stage: {e}"))?,
        )
    } else {
        None
    };
    let topology_type = if (1..=4).contains(&state.topology) {
        state.topology
    } else {
        D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0
    };
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description never releases.
        pRootSignature: unsafe { std::mem::transmute_copy(&root) },
        VS: bytecode(&vs.dxil),
        GS: gs
            .as_ref()
            .map_or_else(D3D12_SHADER_BYTECODE::default, |gs| bytecode(gs)),
        PS: ps
            .as_ref()
            .map_or_else(D3D12_SHADER_BYTECODE::default, |ps| bytecode(&ps.dxil)),
        BlendState: host_blend(&state.blend, &targets),
        SampleMask: state.sample_mask,
        RasterizerState: state.rasterizer,
        DepthStencilState: state.depth,
        InputLayout: D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: if layout.is_empty() {
                std::ptr::null()
            } else {
                layout.as_ptr()
            },
            NumElements: layout.len() as u32,
        },
        IBStripCutValue: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(state.strip_cut),
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE(topology_type),
        NumRenderTargets: targets.NumRenderTargets.min(8),
        RTVFormats: targets.RTFormats,
        DSVFormat: DXGI_FORMAT(pc_format(state.depth_format) as i32),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: state.samples.Count.max(1),
            Quality: state.samples.Quality,
        },
        ..Default::default()
    };
    // SAFETY: the description points at live data.
    let pso = unsafe { device.CreateGraphicsPipelineState(&desc) }.map_err(|e| {
        format!(
            "the card refused a graphics pipeline: {e} {}",
            adapter::messages()
        )
    })?;
    Ok(HostPipeline {
        pso,
        root,
        compute: false,
        stages: data,
        views,
        topology_type,
        vertex_slots,
        rects,
    })
}
