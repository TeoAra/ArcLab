//! Query heaps and command signatures: descriptions the title's command lists name later.
//!
//! A query heap holds timestamps, occlusion counts or pipeline statistics that lists write
//! and resolve into memory. On the B580 its queries will be the card's own: the title times
//! its frame with timestamps (and sizes its dynamic resolution by them), so they should
//! measure the B580's real work. A command signature describes the records `ExecuteIndirect`
//! reads. Both keep their descriptions for now.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandSignature, ID3D12QueryHeap};
use windows::core::Interface;

use crate::device;
use crate::object::{
    self, BASE_IIDS, COMMAND_SIGNATURE, E_INVALIDARG, HRESULT, Iid, Object, PAGEABLE_IIDS, QUERY_HEAP, Table,
    This, iid_of, missing_table,
};

/// `D3D12_QUERY_HEAP_DESC`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueryHeapDesc {
    pub kind: u32,
    pub count: u32,
    pub nodes: u32,
}

/// A console query heap.
#[repr(C)]
pub struct QueryHeap {
    object: Object,
    pub desc: QueryHeapDesc,
}

const QUERY_HEAP_IID: Iid = iid_of(ID3D12QueryHeap::IID);

fn heap_answers(iid: &Iid) -> bool {
    *iid == QUERY_HEAP_IID || PAGEABLE_IIDS.contains(iid)
}

fn kind_name(kind: u32) -> &'static str {
    match kind {
        0 => "occlusion",
        1 => "timestamp",
        2 => "pipeline statistics",
        3 => "stream output statistics",
        4 => "video decode statistics",
        5 => "copy queue timestamp",
        6 => "pipeline statistics 1",
        _ => "unknown",
    }
}

/// Device method `CreateQueryHeap(desc, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_heap(
    _device: This,
    desc: *const QueryHeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::info!(kind = kind_name(desc.kind), count = desc.count, "query heap");
    let heap = Box::new(QueryHeap {
        object: Object::new(&HEAP_FUNCTIONS),
        desc,
    });
    object::hand_out(QUERY_HEAP, heap, iid, out, heap_answers)
}

extern "system" fn heap_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(QUERY_HEAP, this, iid, out, heap_answers)
}

extern "system" fn heap_release(this: This) -> u32 {
    object::release_boxed::<QueryHeap>(this)
}

static HEAP_FUNCTIONS: Table = {
    let mut t = missing_table!(QUERY_HEAP);
    t.0[0] = heap_query as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = heap_release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t
};

/// `D3D12_COMMAND_SIGNATURE_DESC`: the record stride, the arguments (each a type and up to
/// three words), the nodes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SignatureDesc {
    pub stride: u32,
    pub count: u32,
    pub arguments: *const [u32; 4],
    pub nodes: u32,
}

/// A console command signature.
#[repr(C)]
pub struct Signature {
    object: Object,
    pub stride: u32,
    pub arguments: Vec<[u32; 4]>,
}

const SIGNATURE_IID: Iid = iid_of(ID3D12CommandSignature::IID);

fn signature_answers(iid: &Iid) -> bool {
    *iid == SIGNATURE_IID || PAGEABLE_IIDS.contains(iid) || BASE_IIDS.contains(iid)
}

/// Device method `CreateCommandSignature(desc, root signature, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_signature(
    _device: This,
    desc: *const SignatureDesc,
    _root: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.arguments.is_null() && desc.count > 0 {
        return E_INVALIDARG;
    }
    let arguments = if desc.count == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `count` argument descriptions.
        unsafe { std::slice::from_raw_parts(desc.arguments, desc.count as usize) }.to_vec()
    };
    static MADE: AtomicU64 = AtomicU64::new(0);
    if MADE.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::info!(stride = desc.stride, ?arguments, "command signature");
    }
    let signature = Box::new(Signature {
        object: Object::new(&SIGNATURE_FUNCTIONS),
        stride: desc.stride,
        arguments,
    });
    object::hand_out(COMMAND_SIGNATURE, signature, iid, out, signature_answers)
}

extern "system" fn signature_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(COMMAND_SIGNATURE, this, iid, out, signature_answers)
}

extern "system" fn signature_release(this: This) -> u32 {
    object::release_boxed::<Signature>(this)
}

static SIGNATURE_FUNCTIONS: Table = {
    let mut t = missing_table!(COMMAND_SIGNATURE);
    t.0[0] = signature_query as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = signature_release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t
};
