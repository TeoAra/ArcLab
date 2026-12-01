//! Two presented planes as one image: the console's display puts the second (the interface)
//! over the first (the scene), each scaled to the screen. The title presents so on the Series
//! S ArcLab presents: its start screen is all in the second plane (3840x2160), over a first
//! plane (1920x1080) its scene has not drawn into yet. The VIctory projects' notes give the
//! blend: the interface's colour is premultiplied, `over.rgb + scene.rgb * (1 - over.a)`.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::{PCSTR, s};

use crate::texture::{HostTexture, transition, view_format};

const SOURCE: &str = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=2), visibility=SHADER_VISIBILITY_PIXEL), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
Texture2D<float4> scene : register(t0);
Texture2D<float4> over : register(t1);
SamplerState smooth_ : register(s0);
struct V { float4 at : SV_Position; float2 uv : TEXCOORD0; };
[RootSignature(RS)]
V vs(uint id : SV_VertexID) {
    V v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.at = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}
[RootSignature(RS)]
float4 ps(V v) : SV_Target {
    float4 s = scene.SampleLevel(smooth_, v.uv, 0);
    float4 o = over.SampleLevel(smooth_, v.uv, 0);
    return float4(saturate(o.rgb + s.rgb * (1 - saturate(o.a))), 1);
}
"#;

/// Descriptor pairs in the ring: a pair must last until its present's list has run, and the
/// presenter waits for a back buffer's last list before it uses that buffer again.
const RING: u32 = 8;

pub struct Composer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    targets: ID3D12DescriptorHeap,
    view_step: usize,
    target_step: usize,
    next: u32,
}

// SAFETY: D3D12 objects, used under the presenter's mutex.
unsafe impl Send for Composer {}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointers are ours.
    let asked = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("compose"),
            None,
            None,
            entry,
            target,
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
            Err(format!("the composition shader did not compile: {e:?} {text}"))
        }
    }
}

fn bytes(b: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob's own buffer, alive with it.
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()) }
}

impl Composer {
    /// The pass, drawing into back buffers of `format` (`buffers` of them).
    pub fn make(device: &ID3D12Device, format: DXGI_FORMAT, buffers: u32) -> Result<Composer, String> {
        let vs = compile(s!("vs"), s!("vs_5_1"))?;
        let ps = compile(s!("ps"), s!("ps_5_1"))?;
        // SAFETY: plain D3D12 calls with the blobs just compiled.
        unsafe {
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, bytes(&vs))
                .map_err(|e| e.to_string())?;
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: vs.GetBufferPointer(),
                    BytecodeLength: vs.GetBufferSize(),
                },
                PS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: ps.GetBufferPointer(),
                    BytecodeLength: ps.GetBufferSize(),
                },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            desc.RTVFormats[0] = format;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let pso: ID3D12PipelineState = device
                .CreateGraphicsPipelineState(&desc)
                .map_err(|e| e.to_string())?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2 * RING,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let targets: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: buffers,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            Ok(Composer {
                root,
                pso,
                views,
                targets,
                view_step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize,
                target_step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize,
                next: 0,
            })
        }
    }

    /// Records into `list` the composition of `over` on `scene` into `back` (back buffer
    /// `index`, `width` by `height`, in the present state before and after).
    #[allow(clippy::too_many_arguments)]
    pub fn compose(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        index: u32,
        width: u32,
        height: u32,
        scene: &HostTexture,
        over: &HostTexture,
    ) {
        let pair = self.next % RING;
        self.next += 1;
        // SAFETY: plain D3D12 calls on the open list with live objects of ours and the
        // title's textures, which every list leaves in the common state.
        unsafe {
            let cpu =
                self.views.GetCPUDescriptorHandleForHeapStart().ptr + (2 * pair) as usize * self.view_step;
            let gpu = self.views.GetGPUDescriptorHandleForHeapStart().ptr
                + u64::from(2 * pair) * self.view_step as u64;
            for (k, t) in [scene, over].into_iter().enumerate() {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: view_format(t.format),
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(
                    &t.texture,
                    Some(&desc),
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: cpu + k * self.view_step,
                    },
                );
            }
            let rtv = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: self.targets.GetCPUDescriptorHandleForHeapStart().ptr
                    + index as usize * self.target_step,
            };
            device.CreateRenderTargetView(back, None, rtv);
            let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
            list.ResourceBarrier(&[
                transition(&scene.texture, D3D12_RESOURCE_STATE_COMMON, read),
                transition(&over.texture, D3D12_RESOURCE_STATE_COMMON, read),
                transition(
                    back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                ),
            ]);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetGraphicsRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu });
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                right: width as i32,
                bottom: height as i32,
                ..Default::default()
            }]);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 1, 0, 0);
            list.ResourceBarrier(&[
                transition(&scene.texture, read, D3D12_RESOURCE_STATE_COMMON),
                transition(&over.texture, read, D3D12_RESOURCE_STATE_COMMON),
                transition(
                    back,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PRESENT,
                ),
            ]);
        }
    }
}
