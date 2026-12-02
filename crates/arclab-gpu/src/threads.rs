//! Indirect dispatches the console counts in threads: the command signatures of argument 105,
//! whose records hold a dispatch's counts (the VIctory projects' notes call it
//! `DISPATCH_SINGLE`). Run as groups, their counts launched far more threads than the console
//! does and hung the B580 half a second after the first one (measured). A small program of
//! ArcLab's turns each record into the threads along X and the groups that hold the threads, on
//! the card, and the title's program runs through a B580 command signature that first sets the
//! user-data word telling it how many threads run (`USER_DISPATCH_THREADS_X`), as `DispatchX`
//! does for direct dispatches.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use crate::adapter;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=5, b0), SRV(t0), UAV(u0)"
ByteAddressBuffer records : register(t0);
RWByteAddressBuffer converted : register(u0);
cbuffer Shape : register(b0) { uint stride; uint count; uint sx; uint sy; uint sz; };
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    if (i >= count) return;
    uint3 t = records.Load3(i * stride);
    uint4 r = uint4(t.x, (t.x + sx - 1) / sx, (t.y + sy - 1) / sy, (t.z + sz - 1) / sz);
    converted.Store4(i * 16, r);
}
"#;

/// The converting program and its root signature.
struct Converter {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Converter {}
// SAFETY: as above.
unsafe impl Sync for Converter {}

fn compile() -> Result<ID3DBlob, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointers are ours.
    let asked = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("threads"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    match (asked, code) {
        (Ok(()), Some(c)) => Ok(c),
        (e, _) => {
            let text = errors
                // SAFETY: the compiler's message blob.
                .map(|b| unsafe {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        b.GetBufferPointer().cast::<u8>(),
                        b.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            Err(format!("the threads program did not compile: {e:?} {text}"))
        }
    }
}

fn converter() -> Option<&'static Converter> {
    static MADE: LazyLock<Option<Converter>> = LazyLock::new(|| {
        let made = (|| -> Result<Converter, String> {
            let card = adapter::host().map_err(str::to_owned)?;
            let blob = compile()?;
            // SAFETY: the blob's own buffer, alive with it.
            let bytes = unsafe {
                std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            };
            // SAFETY: plain D3D12 calls with the program just compiled (its root signature in it).
            let root: ID3D12RootSignature =
                unsafe { card.device.CreateRootSignature(0, bytes) }.map_err(|e| e.to_string())?;
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            };
            // SAFETY: as above.
            let pso = unsafe { card.device.CreateComputePipelineState(&desc) }.map_err(|e| e.to_string())?;
            Ok(Converter { root, pso })
        })();
        made.map_err(|e| tracing::warn!(error = e, "no program for dispatches counted in threads"))
            .ok()
    });
    MADE.as_ref()
}

/// A list's memory for converted records: a buffer of the card's, and how much of it the
/// recording has used.
pub(crate) struct Scratch {
    buffer: ID3D12Resource,
    used: u64,
    /// In the indirect argument state (else the common state).
    arguments: bool,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Scratch {}

/// The bytes of a list's buffer.
const SCRATCH: u64 = 64 << 10;

impl Scratch {
    fn new() -> Option<Scratch> {
        let card = adapter::host().ok()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: SCRATCH,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a plain D3D12 call with a valid description.
        unsafe {
            card.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        }
        .ok()?;
        let buffer = buffer?;
        adapter::name(&buffer, "a list's converted dispatches");
        Some(Scratch {
            buffer,
            used: 0,
            arguments: false,
        })
    }

    /// A new recording starts: the buffer is used from its start again (the list runs again
    /// only once its last run is done).
    pub(crate) fn reset(&mut self) {
        self.used = 0;
    }

    /// Back in the common state, for the list's end.
    pub(crate) fn back(&mut self, list: &ID3D12GraphicsCommandList) {
        if self.arguments {
            barrier(
                list,
                &self.buffer,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                D3D12_RESOURCE_STATE_COMMON,
            );
            self.arguments = false;
        }
    }
}

fn barrier(
    list: &ID3D12GraphicsCommandList,
    buffer: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    // SAFETY: a plain D3D12 call on the open list with our own buffer.
    unsafe { list.ResourceBarrier(&[crate::texture::transition(buffer, before, after)]) };
}

/// The B580 command signature of a record `[threads along X, groups X, Y, Z]`: the user-data
/// word at `word` of the title program's first root parameter set first, when it reads one.
fn signature(root: &ID3D12RootSignature, word: Option<u32>) -> Option<ID3D12CommandSignature> {
    struct Made(HashMap<(usize, Option<u32>), Option<ID3D12CommandSignature>>);
    // SAFETY: D3D12 objects are free-threaded.
    unsafe impl Send for Made {}
    static MADE: LazyLock<Mutex<Made>> = LazyLock::new(|| Mutex::new(Made(HashMap::new())));
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.0
        .entry((root.as_raw() as usize, word))
        .or_insert_with(|| {
            let card = adapter::host().ok()?;
            let dispatch = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                ..Default::default()
            };
            let mut arguments = Vec::new();
            if let Some(word) = word {
                arguments.push(D3D12_INDIRECT_ARGUMENT_DESC {
                    Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                    Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                        Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                            RootParameterIndex: 0,
                            DestOffsetIn32BitValues: word,
                            Num32BitValuesToSet: 1,
                        },
                    },
                });
            }
            arguments.push(dispatch);
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 16,
                NumArgumentDescs: arguments.len() as u32,
                pArgumentDescs: arguments.as_ptr(),
                NodeMask: 0,
            };
            let mut signature: Option<ID3D12CommandSignature> = None;
            // SAFETY: a plain D3D12 call; the root signature goes with the constant argument.
            let asked = unsafe {
                card.device.CreateCommandSignature(&desc, word.map(|_| root), &mut signature)
            };
            if let Err(e) = &asked {
                tracing::warn!(?word, error = %e, "no B580 command signature for dispatches counted in threads");
            }
            asked.ok().and(signature)
        })
        .clone()
}

/// Converts `most` records of `stride` bytes at the card's address `records` for a program of
/// `size` threads a group, into the list's scratch memory: where the converted records start,
/// and the command signature that runs them (for the title's root signature `root`, whose
/// program reads its thread count at user-data `word`). The list's root signature and pipeline
/// are ArcLab's after this: the caller binds the title's again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn convert(
    list: &ID3D12GraphicsCommandList,
    scratch: &mut Option<Scratch>,
    records: u64,
    stride: u32,
    most: u32,
    size: [u32; 3],
    root: &ID3D12RootSignature,
    word: Option<u32>,
) -> Result<(ID3D12Resource, u64, ID3D12CommandSignature), &'static str> {
    let c = converter().ok_or("no program for dispatches counted in threads")?;
    let signature =
        signature(root, word).ok_or("no B580 command signature for dispatches counted in threads")?;
    if scratch.is_none() {
        *scratch = Scratch::new();
    }
    let s = scratch.as_mut().ok_or("no memory for converted dispatches")?;
    let bytes = u64::from(most) * 16;
    if s.used + bytes > SCRATCH {
        return Err("more dispatches counted in threads than a list's memory holds");
    }
    let at = s.used;
    s.used += bytes;
    // SAFETY: plain D3D12 calls on the open list with our program, our buffer and the title's
    // memory in place.
    unsafe {
        if s.arguments {
            barrier(
                list,
                &s.buffer,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        } else {
            barrier(
                list,
                &s.buffer,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        }
        list.SetComputeRootSignature(&c.root);
        list.SetPipelineState(&c.pso);
        let shape = [stride, most, size[0].max(1), size[1].max(1), size[2].max(1)];
        list.SetComputeRoot32BitConstants(0, 5, shape.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, records);
        list.SetComputeRootUnorderedAccessView(2, s.buffer.GetGPUVirtualAddress() + at);
        list.Dispatch(most.div_ceil(64), 1, 1);
        barrier(
            list,
            &s.buffer,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        );
    }
    s.arguments = true;
    Ok((s.buffer.clone(), at, signature))
}
