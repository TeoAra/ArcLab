//! Names of console method slots, for the log.
//!
//! The console device's table starts as the PC's `ID3D12Device` (IUnknown, the object
//! methods, then the device methods in PC order, slots 0-43); its additions after that are
//! the console's own. Every other object starts as a PC device child (IUnknown, the object
//! methods, `GetDevice`). The console names below are what the VIctory projects' notes say
//! those slots do.

use crate::object::{
    ADAPTER, ALLOCATOR, DESCRIPTOR_HEAP, DEVICE, DXGI_DEVICE, FACTORY, FENCE, LIST, OUTPUT, QUEUE, RESOURCE,
};

/// `ID3D12Device`'s methods, slots 0-43, in PC order.
const DEVICE_PC: [&str; 44] = [
    "QueryInterface",
    "AddRef",
    "Release",
    "GetPrivateData",
    "SetPrivateData",
    "SetPrivateDataInterface",
    "SetName",
    "GetNodeCount",
    "CreateCommandQueue",
    "CreateCommandAllocator",
    "CreateGraphicsPipelineState",
    "CreateComputePipelineState",
    "CreateCommandList",
    "CheckFeatureSupport",
    "CreateDescriptorHeap",
    "GetDescriptorHandleIncrementSize",
    "CreateRootSignature",
    "CreateConstantBufferView",
    "CreateShaderResourceView",
    "CreateUnorderedAccessView",
    "CreateRenderTargetView",
    "CreateDepthStencilView",
    "CreateSampler",
    "CopyDescriptors",
    "CopyDescriptorsSimple",
    "GetResourceAllocationInfo",
    "GetCustomHeapProperties",
    "CreateCommittedResource",
    "CreateHeap",
    "CreatePlacedResource",
    "CreateReservedResource",
    "CreateSharedHandle",
    "OpenSharedHandle",
    "OpenSharedHandleByName",
    "MakeResident",
    "Evict",
    "CreateFence",
    "GetDeviceRemovedReason",
    "GetCopyableFootprints",
    "CreateQueryHeap",
    "SetStablePowerState",
    "CreateCommandSignature",
    "GetResourceTiling",
    "GetAdapterLuid",
];

/// The console's own device methods by byte offset.
const DEVICE_CONSOLE: [(usize, &str); 20] = [
    (0x180, "console: create a command queue (X)"),
    (0x1c8, "console: unknown"),
    (0x1e8, "console: create a sampler (X)"),
    (0x1f0, "console: create a compute pipeline (X)"),
    (0x218, "console: unknown"),
    (0x228, "console: debug error filter"),
    (0x230, "console: create a placed shader resource view"),
    (0x238, "console: create a placed unordered access view"),
    (0x248, "console: create a command list (X)"),
    (0x250, "console: register a page pool"),
    (0x258, "console: unregister a page pool"),
    (0x260, "console: create a committed resource (X)"),
    (0x270, "console: set the frame interval"),
    (0x278, "console: schedule a frame event"),
    (0x280, "console: wait for a frame event"),
    (0x288, "console: frame statistics"),
    (0x2b0, "console: create a pipeline state from a stream"),
    (0x360, "console: resource allocation info (X)"),
    (0x3f8, "console: create a committed resource (X2)"),
    (0x428, "console: create a resource at an address"),
];

/// A device child's first methods: IUnknown, `ID3D12Object`, `GetDevice`.
const CHILD: [&str; 8] = [
    "QueryInterface",
    "AddRef",
    "Release",
    "GetPrivateData",
    "SetPrivateData",
    "SetPrivateDataInterface",
    "SetName",
    "GetDevice",
];

/// The command queue's methods after a device child's, in the layout the title uses
/// (`ID3D12Device11`'s: from `Signal` on, two slots later than the PC's).
const QUEUE_SLOTS: [(usize, &str); 16] = [
    (8, "UpdateTileMappings"),
    (9, "CopyTileMappings"),
    (10, "ExecuteCommandLists"),
    (11, "SetMarker"),
    (12, "BeginEvent"),
    (13, "EndEvent"),
    (16, "Signal"),
    (17, "Wait"),
    (18, "GetTimestampFrequency"),
    (23, "console: suspend"),
    (24, "console: resume"),
    (28, "GetDesc"),
    (31, "console: copy page mappings"),
    (32, "console: PresentX"),
    (34, "console: signal (X)"),
    (35, "console: execute with a frame token"),
];

/// The fence's methods after a device child's.
const FENCE_SLOTS: [(usize, &str); 5] = [
    (8, "GetCompletedValue"),
    (9, "SetEventOnCompletion"),
    (10, "Signal"),
    (11, "GetCreationFlags"),
    (12, "console: the value's address"),
];

/// The command allocator's methods after a device child's.
const ALLOCATOR_SLOTS: [(usize, &str); 2] = [(8, "Reset"), (9, "console: allocation callback")];

/// The command list's methods after a device child's, in the layout the title uses
/// (`ID3D12Device11`'s: from `ExecuteIndirect` on, two slots later than older titles').
const LIST_SLOTS: [(usize, &str); 62] = [
    (8, "GetType"),
    (9, "Close"),
    (10, "Reset"),
    (11, "ClearState"),
    (12, "DrawInstanced"),
    (13, "DrawIndexedInstanced"),
    (14, "Dispatch"),
    (15, "CopyBufferRegion"),
    (16, "CopyTextureRegion"),
    (17, "CopyResource"),
    (18, "CopyTiles"),
    (19, "ResolveSubresource"),
    (20, "IASetPrimitiveTopology"),
    (21, "RSSetViewports"),
    (22, "RSSetScissorRects"),
    (23, "OMSetBlendFactor"),
    (24, "OMSetStencilRef"),
    (25, "SetPipelineState"),
    (26, "ResourceBarrier"),
    (27, "ExecuteBundle"),
    (28, "BeginQuery"),
    (29, "EndQuery"),
    (30, "ResolveQueryData"),
    (32, "SetDescriptorHeaps"),
    (33, "SetComputeRootSignature"),
    (34, "SetGraphicsRootSignature"),
    (35, "SetComputeRootDescriptorTable"),
    (36, "SetGraphicsRootDescriptorTable"),
    (37, "SetComputeRoot32BitConstant"),
    (38, "SetGraphicsRoot32BitConstant"),
    (39, "SetComputeRoot32BitConstants"),
    (40, "SetGraphicsRoot32BitConstants"),
    (41, "SetComputeRootConstantBufferView"),
    (42, "SetGraphicsRootConstantBufferView"),
    (43, "SetComputeRootShaderResourceView"),
    (44, "SetGraphicsRootShaderResourceView"),
    (45, "SetComputeRootUnorderedAccessView"),
    (46, "SetGraphicsRootUnorderedAccessView"),
    (47, "IASetIndexBuffer"),
    (48, "IASetVertexBuffers"),
    (50, "OMSetRenderTargets"),
    (51, "ClearDepthStencilView"),
    (52, "ClearRenderTargetView"),
    (61, "ExecuteIndirect"),
    (62, "console: copy memory"),
    (70, "OMSetDepthBounds"),
    (71, "console: write 32 bits when the work before is done"),
    (72, "console: write 64 bits when the work before is done"),
    (73, "console: wait for a 32-bit value in memory"),
    (74, "console: wait for a 64-bit value in memory"),
    (75, "console: pixel shader depth order"),
    (80, "console: dispatch (X)"),
    (85, "console: copy texture region (X)"),
    (86, "console: copy resource (X)"),
    (100, "console: dispatch mesh (X)"),
    (101, "console: driver hint"),
    (126, "RSSetShadingRate"),
    (129, "DispatchMesh"),
    (131, "console: sync at the top of the pipe"),
    (132, "console: sync at the bottom of the pipe"),
    (139, "console: reset (X)"),
    (146, "console: barrier groups"),
];

/// The resource's methods after a device child's (`ID3D12Resource` to `ID3D12Resource2`).
const RESOURCE_SLOTS: [(usize, &str); 9] = [
    (8, "Map"),
    (9, "Unmap"),
    (10, "GetDesc"),
    (11, "GetGPUVirtualAddress"),
    (12, "WriteToSubresource"),
    (13, "ReadFromSubresource"),
    (14, "GetHeapProperties"),
    (15, "GetProtectedResourceSession"),
    (16, "GetDesc1"),
];

/// The descriptor heap's methods after a device child's.
const DESCRIPTOR_HEAP_SLOTS: [(usize, &str); 3] = [
    (8, "GetDesc"),
    (9, "GetCPUDescriptorHandleForHeapStart"),
    (10, "GetGPUDescriptorHandleForHeapStart"),
];

/// A DXGI object's first methods: IUnknown, `IDXGIObject`.
const DXGI_OBJECT: [&str; 7] = [
    "QueryInterface",
    "AddRef",
    "Release",
    "SetPrivateData",
    "SetPrivateDataInterface",
    "GetPrivateData",
    "GetParent",
];

/// The DXGI device's methods after a DXGI object's (`IDXGIDevice` to `IDXGIDevice2`).
const DXGI_DEVICE_SLOTS: [(usize, &str); 10] = [
    (7, "GetAdapter"),
    (8, "CreateSurface"),
    (9, "QueryResourceResidency"),
    (10, "SetGPUThreadPriority"),
    (11, "GetGPUThreadPriority"),
    (12, "SetMaximumFrameLatency"),
    (13, "GetMaximumFrameLatency"),
    (14, "OfferResources"),
    (15, "ReclaimResources"),
    (16, "EnqueueSetEvent"),
];

/// The adapter's methods after a DXGI object's (`IDXGIAdapter` to `IDXGIAdapter2`).
const ADAPTER_SLOTS: [(usize, &str); 5] = [
    (7, "EnumOutputs"),
    (8, "GetDesc"),
    (9, "CheckInterfaceSupport"),
    (10, "GetDesc1"),
    (11, "GetDesc2"),
];

/// The factory's methods after a DXGI object's (`IDXGIFactory`, `IDXGIFactory1`).
const FACTORY_SLOTS: [(usize, &str); 7] = [
    (7, "EnumAdapters"),
    (8, "MakeWindowAssociation"),
    (9, "GetWindowAssociation"),
    (10, "CreateSwapChain"),
    (11, "CreateSoftwareAdapter"),
    (12, "EnumAdapters1"),
    (13, "IsCurrent"),
];

/// The output's methods after a DXGI object's: the PC's twelve, then the console's.
const OUTPUT_SLOTS: [(usize, &str); 13] = [
    (7, "GetDesc"),
    (8, "GetDisplayModeList"),
    (9, "FindClosestMatchingMode"),
    (10, "WaitForVBlank"),
    (11, "TakeOwnership"),
    (12, "ReleaseOwnership"),
    (13, "GetGammaControlCapabilities"),
    (14, "SetGammaControl"),
    (15, "GetGammaControl"),
    (16, "SetDisplaySurface"),
    (17, "GetDisplaySurfaceData"),
    (18, "GetFrameStatistics"),
    (21, "console: display modes"),
];

fn find(slots: &[(usize, &'static str)], slot: usize) -> &'static str {
    slots
        .iter()
        .find(|(s, _)| *s == slot)
        .map_or("console: unnamed", |(_, n)| n)
}

/// The name of slot `slot` of objects of `kind`.
pub fn name(kind: usize, slot: usize) -> &'static str {
    match kind {
        DEVICE if slot < DEVICE_PC.len() => DEVICE_PC[slot],
        DEVICE => DEVICE_CONSOLE
            .iter()
            .find(|(o, _)| *o == slot * 8)
            .map_or("console: unnamed", |(_, n)| n),
        DXGI_DEVICE | ADAPTER | FACTORY | OUTPUT if slot < DXGI_OBJECT.len() => DXGI_OBJECT[slot],
        DXGI_DEVICE => find(&DXGI_DEVICE_SLOTS, slot),
        ADAPTER => find(&ADAPTER_SLOTS, slot),
        FACTORY => find(&FACTORY_SLOTS, slot),
        OUTPUT => find(&OUTPUT_SLOTS, slot),
        _ if slot < CHILD.len() => CHILD[slot],
        QUEUE => find(&QUEUE_SLOTS, slot),
        FENCE => find(&FENCE_SLOTS, slot),
        ALLOCATOR => find(&ALLOCATOR_SLOTS, slot),
        LIST => find(&LIST_SLOTS, slot),
        RESOURCE => find(&RESOURCE_SLOTS, slot),
        DESCRIPTOR_HEAP => find(&DESCRIPTOR_HEAP_SLOTS, slot),
        _ => "unnamed",
    }
}
