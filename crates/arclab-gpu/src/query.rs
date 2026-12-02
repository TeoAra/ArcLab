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

/// The command signature `this` is, if it is not null.
pub(crate) fn signature<'a>(this: This) -> Option<&'a Signature> {
    // SAFETY: the title passes its command signatures where they go; null is none.
    unsafe { this.cast::<Signature>().as_ref() }
}

/// The record a signature of one draw or dispatch argument describes: its
/// `D3D12_INDIRECT_ARGUMENT_TYPE` (0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch; the
/// console's 105 is not known), when the signature has only that argument.
pub(crate) fn single_argument(s: &Signature) -> Option<u32> {
    match s.arguments.as_slice() {
        [only] => Some(only[0]),
        _ => None,
    }
}

/// The B580's command signature of one argument of `kind`, records `stride` bytes apart (no
/// root signature: such a signature changes no root arguments), made once.
pub(crate) fn host_signature(
    kind: u32,
    stride: u32,
) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_SIGNATURE_DESC, D3D12_INDIRECT_ARGUMENT_DESC, D3D12_INDIRECT_ARGUMENT_TYPE,
    };
    struct Made(HashMap<(u32, u32), Option<ID3D12CommandSignature>>);
    // SAFETY: D3D12 objects are free-threaded.
    unsafe impl Send for Made {}
    static MADE: LazyLock<Mutex<Made>> = LazyLock::new(|| Mutex::new(Made(HashMap::new())));
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.0
        .entry((kind, stride))
        .or_insert_with(|| {
            let card = crate::adapter::host().ok()?;
            let argument = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
                ..Default::default()
            };
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: stride,
                NumArgumentDescs: 1,
                pArgumentDescs: &argument,
                NodeMask: 0,
            };
            let mut signature: Option<ID3D12CommandSignature> = None;
            // SAFETY: a plain D3D12 call with a description of one argument.
            let made = unsafe { card.device.CreateCommandSignature(&desc, None, &mut signature) };
            if let Err(e) = &made {
                tracing::warn!(kind, stride, error = %e, "the B580 made no command signature");
            }
            made.ok().and(signature)
        })
        .clone()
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
