//! Pipelines: the title's shader programs and fixed-function state, as B580 pipelines.
//!
//! The title makes its pipelines through four device methods at start-up: 0x2b0 (a pipeline
//! state stream, as `ID3D12Device2::CreatePipelineState`), 0x1f0 (the console's compute
//! pipeline), and 0x1c8 and 0x218, whose descriptions are not known yet. Its ray-tracing
//! structure builder (`XboxBvhBuilder.dll`) makes its compute pipelines through 0x1f0 too, and
//! throws if one fails.
//!
//! A pipeline keeps the title's shader code (the console GPU's, in a DXBC-style container)
//! and its description. What the B580 runs is made from them: the shaders translated to DXIL
//! (`arclab-shader`) and a B580 pipeline state. That is the next step; until it is written a
//! pipeline is the title's side only, and the commands that use it record nothing.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;
use windows::core::Interface;

use crate::device;
use crate::object::{
    self, BASE_IIDS, E_INVALIDARG, E_NOTIMPL, HRESULT, Iid, Object, PAGEABLE_IIDS, PIPELINE, Table, This,
    iid_of, missing_table,
};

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

/// A console pipeline.
#[repr(C)]
pub struct Pipeline {
    object: Object,
    /// What the title's inlined code reads of a pipeline (the console's precompiled packet):
    /// zeros, so that it takes the table's methods (the VIctory projects' notes).
    packet: [u64; 8],
    pub shaders: Vec<Shader>,
    /// A pipeline state stream's bytes, as the title passed them (graphics pipelines' state).
    pub stream: Option<Box<[u8]>>,
}

/// Pipelines made, by kind (compute, stream), for the log.
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn hand_out(
    kind: usize,
    shaders: Vec<Shader>,
    stream: Option<Box<[u8]>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let n = MADE[kind].fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 4 || n.is_power_of_two() {
        tracing::info!(
            kind = ["compute", "stream"][kind],
            n,
            ?shaders,
            stream_bytes = stream.as_ref().map_or(0, |s| s.len()),
            "pipeline (the title's side; the B580's is the next step)"
        );
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        shaders,
        stream,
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
/// shaders of the stream, and its bytes for the rest of the state.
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
    let bytes: Box<[u8]> = unsafe { std::slice::from_raw_parts(desc.stream, desc.size) }.into();
    let mut shaders = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let kind = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "a pipeline stream subobject of a type not sized yet: the rest is kept as bytes"
            );
            break;
        };
        if let Some(stage) = stage
            && at + 24 <= bytes.len()
        {
            // SAFETY: the subobject's bytecode, after its 8-byte type field.
            let b = unsafe { (bytes.as_ptr().add(at + 8) as *const Bytecode).read_unaligned() };
            shaders.extend(copy(stage, &b));
        }
        at += size;
    }
    hand_out(1, shaders, Some(bytes), iid, out)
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
