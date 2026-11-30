//! The device the title gets from `D3D12XboxCreateDevice`.
//!
//! Laid out as the title's inlined code expects (layout from the VIctory projects' notes):
//! the object header, the GPU address of a null constant buffer, then a block whose first
//! byte, when non-zero, sends calls the title would otherwise inline through the table: 0x58
//! bytes. Its table starts as the PC's `ID3D12Device`; console methods follow. Methods ArcLab
//! has not written log their offset and fail (`object::missing`), so a run lists what the
//! title needs, in the order it needs it.

use std::ffi::c_void;

use crate::object::{
    self, BASE_IIDS, DEVICE, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, HRESULT, Iid, Object, S_OK,
    Table, This, guid, guid_text, missing_table,
};
use crate::{
    adapter, allocator, descriptor, dxgi, fence, frame, heap, list, pipeline, query, queue, resource, root,
};

/// `ID3D12Device`, then the levels the console's device also answers to, as on PC:
/// `ID3D12Device1` to `ID3D12Device8`, and `ID3D12Device11` (the title creates its device as
/// that one; ids from the PC headers).
const IIDS: [Iid; 10] = [
    guid(
        0x189819f1,
        0x1db6,
        0x4b57,
        [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
    ),
    guid(
        0x77acce80,
        0x638e,
        0x4e65,
        [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e],
    ),
    guid(
        0x30baa41e,
        0xb15b,
        0x475c,
        [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28],
    ),
    guid(
        0x81dadc15,
        0x2bad,
        0x4392,
        [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98],
    ),
    guid(
        0xe865df17,
        0xa9ee,
        0x46f9,
        [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5],
    ),
    guid(
        0x8b4f173b,
        0x2fea,
        0x4b80,
        [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d],
    ),
    guid(
        0xc70b221b,
        0x40e4,
        0x4a17,
        [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc],
    ),
    guid(
        0x5c014b53,
        0x68a1,
        0x4b9b,
        [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b],
    ),
    guid(
        0x728f1fa2,
        0xea11,
        0x4a9f,
        [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9],
    ),
    guid(
        0x5405c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    ),
];

/// The interface version the layouts were checked against (2.4, the VIctory projects'
/// notes: the title passes it).
pub const CHECKED_VERSION: u32 = 0x0002_0004;

/// The console device.
#[repr(C)]
pub struct Device {
    object: Object,
    /// GPU address of a null constant buffer; none yet.
    null_constant_buffer: u64,
    /// Byte 0 non-zero: calls the title would otherwise inline come to the table.
    out_of_line: [u32; 16],
}
const _: () = assert!(size_of::<Device>() == 0x58);

/// One device per process, as on the console.
static DEVICE_OBJECT: Device = Device {
    object: Object::new(&FUNCTIONS),
    null_constant_buffer: 0,
    out_of_line: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};

/// The device's table: what ArcLab has written, then [`object::missing`] everywhere else.
static FUNCTIONS: Table = {
    let mut t = missing_table!(DEVICE);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = object::release as *const ();
    t.0[6] = object::set_name as *const ();
    t.0[7] = node_count as *const ();
    t.0[8] = queue::create as *const ();
    t.0[9] = allocator::create as *const ();
    t.0[11] = pipeline::create_compute as *const ();
    t.0[12] = list::create as *const ();
    t.0[14] = descriptor::create_heap as *const ();
    t.0[15] = descriptor::increment_size as *const ();
    t.0[16] = root::create as *const ();
    t.0[17] = descriptor::create_cbv as *const ();
    t.0[18] = descriptor::create_srv as *const ();
    t.0[19] = descriptor::create_uav as *const ();
    t.0[20] = descriptor::create_rtv as *const ();
    t.0[21] = descriptor::create_dsv as *const ();
    t.0[22] = descriptor::create_sampler as *const ();
    t.0[23] = descriptor::copy as *const ();
    t.0[24] = descriptor::copy_simple as *const ();
    t.0[25] = resource::allocation_info as *const ();
    t.0[26] = heap::custom_properties as *const ();
    t.0[27] = resource::create_committed as *const ();
    t.0[36] = fence::create as *const ();
    t.0[38] = resource::copyable_footprints as *const (); // 0x130
    t.0[39] = query::create_heap as *const ();
    t.0[41] = query::create_signature as *const ();
    t.0[48] = queue::create_x as *const (); // 0x180
    t.0[57] = pipeline::not_known::<0x1c8> as *const (); // 0x1c8
    t.0[62] = pipeline::create_compute_x as *const (); // 0x1f0
    t.0[61] = descriptor::create_sampler_x as *const (); // 0x1e8
    t.0[70] = descriptor::create_placed_srv as *const (); // 0x230
    t.0[67] = pipeline::not_known::<0x218> as *const (); // 0x218
    t.0[71] = descriptor::create_placed_uav as *const (); // 0x238
    t.0[73] = list::create_x as *const (); // 0x248
    t.0[74] = heap::register_page_pool as *const (); // 0x250
    t.0[75] = heap::unregister_page_pool as *const (); // 0x258
    t.0[76] = resource::create_committed as *const (); // 0x260
    t.0[78] = frame::set_interval as *const (); // 0x270
    t.0[79] = frame::schedule as *const (); // 0x278
    t.0[80] = frame::wait as *const (); // 0x280
    t.0[81] = frame::statistics as *const (); // 0x288
    t.0[86] = pipeline::create_stream as *const (); // 0x2b0
    t.0[108] = resource::allocation_info2 as *const (); // 0x360
    t.0[127] = resource::create_committed3 as *const (); // 0x3f8
    t.0[133] = resource::create_at_address as *const (); // 0x428
    t
};

/// The device, as title code holds it.
pub(crate) fn device() -> This {
    (&raw const DEVICE_OBJECT).cast()
}

/// Whether `iid` names the device or one of its levels.
pub(crate) fn is_device(iid: &Iid) -> bool {
    IIDS.contains(iid)
}

/// `D3D12XboxCreateDevice(adapter, parameters, interface, out)`. The parameters start with
/// the interface version; the rest (ring and scratch sizes, features to leave out) is
/// logged. Opens the B580 on the way: no device for the title without one for ArcLab.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if parameters.is_null() || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its parameters (at least 16 words) and an id.
    let (words, iid) = unsafe { (std::slice::from_raw_parts(parameters, 16), &*iid) };
    tracing::info!(
        version = format_args!("{:#x}", words[0]),
        interface = guid_text(iid),
        parameters = format_args!("{:x?}", &words[1..]),
        "D3D12XboxCreateDevice"
    );
    if words[0] != CHECKED_VERSION {
        tracing::warn!(
            version = format_args!("{:#x}", words[0]),
            "device layouts were checked against 2.4 only"
        );
    }
    if !is_device(iid) {
        tracing::warn!(
            interface = guid_text(iid),
            "the device asked for as an unknown interface"
        );
        return E_NOINTERFACE;
    }
    // A device created as an older level comes with older queue and command list layouts
    // (the VIctory projects' notes); ArcLab writes `ID3D12Device11`'s, this title's.
    if *iid != IIDS[9] {
        tracing::error!(
            interface = guid_text(iid),
            "the device asked for as an older level: ArcLab writes ID3D12Device11's layouts only"
        );
        return E_NOINTERFACE;
    }
    if let Err(why) = adapter::host() {
        tracing::error!(why, "no graphics card for the title's device");
        return E_FAIL;
    }
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title's out pointer.
    unsafe { *out = device() };
    S_OK
}

fn answers(iid: &Iid) -> bool {
    is_device(iid) || BASE_IIDS.contains(iid)
}

/// `QueryInterface`: the device answers as any of its levels, and hands out its DXGI device.
extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    // SAFETY: the title's id (null is refused by `answer`).
    if let Some(id) = unsafe { iid.as_ref() }
        && dxgi::is_dxgi_device(id)
    {
        return object::answer(DEVICE, dxgi::dxgi_device(), iid, out, dxgi::is_dxgi_device);
    }
    object::answer(DEVICE, this, iid, out, answers)
}

/// `GetDevice(iid, out)`, every device child's method 7: the one device.
pub(crate) extern "system" fn parent(_child: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(DEVICE, device(), iid, out, answers)
}

/// `GetNodeCount`: one GPU.
extern "system" fn node_count(_this: This) -> u32 {
    1
}
