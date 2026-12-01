//! Root signatures: `d3d12_xs.dll`'s serializers.
//!
//! The console's root signature description is laid out as the PC's, and the blob its
//! serializer returns has the PC blob's two methods in the same slots (the VIctory projects'
//! notes), so serializing goes to the PC's own `d3d12.dll` once the console's flags (bit 24
//! and up) are cleared. The blob is what the title later passes to `CreateRootSignature`;
//! the B580 binds translated shaders with root signatures of ArcLab's (`arclab-shader`'s
//! binding scheme), not this one.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION, D3D12_ROOT_SIGNATURE_DESC, D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
    D3D12SerializeRootSignature, D3D12SerializeVersionedRootSignature,
};

use crate::object::{E_INVALIDARG, HRESULT, S_OK, missing_table};

/// The console's own root signature flags.
const CONSOLE_FLAGS: u32 = 0xff00_0000;

/// The flags of a description, and where they are: the last field of every version's.
fn clear_console_flags(flags: &mut u32) {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if *flags & CONSOLE_FLAGS != 0 && SEEN.fetch_add(1, Ordering::Relaxed) < 4 {
        tracing::info!(
            flags = format_args!("{:#x}", *flags),
            "a root signature with console flags, cleared for the PC's serializer"
        );
    }
    *flags &= !CONSOLE_FLAGS;
}

fn result(r: windows::core::Result<()>) -> HRESULT {
    match r {
        Ok(()) => S_OK,
        Err(e) => {
            tracing::warn!(error = %e, "the PC's serializer refused a root signature");
            e.code().0
        }
    }
}

/// `d3d12_xs!D3D12SerializeVersionedRootSignature(desc, blob out, error blob out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn serialize_versioned(
    desc: *const D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if blob.is_null() {
        return E_INVALIDARG;
    }
    let mut d = *desc;
    // SAFETY: every version's description starts with the 1.0 fields, flags last.
    clear_console_flags(unsafe { &mut d.Anonymous.Desc_1_0.Flags.0 }.cast_signed_mut());
    // SAFETY: a plain D3D12 call; the out pointers are the title's, laid out as
    // `Option<ID3DBlob>`.
    result(unsafe {
        D3D12SerializeVersionedRootSignature(
            &d,
            blob.cast::<Option<ID3DBlob>>(),
            (!error.is_null()).then(|| error.cast::<Option<ID3DBlob>>()),
        )
    })
}

/// `d3d12_xs!D3D12SerializeRootSignature(desc, version, blob out, error blob out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn serialize(
    desc: *const D3D12_ROOT_SIGNATURE_DESC,
    version: i32,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if blob.is_null() {
        return E_INVALIDARG;
    }
    let mut d = *desc;
    clear_console_flags(d.Flags.0.cast_signed_mut());
    // SAFETY: as above.
    result(unsafe {
        D3D12SerializeRootSignature(
            &d,
            D3D_ROOT_SIGNATURE_VERSION(version),
            blob.cast::<Option<ID3DBlob>>(),
            (!error.is_null()).then(|| error.cast::<Option<ID3DBlob>>()),
        )
    })
}

/// A console root signature: the title's blob, read back by the PC's deserializer, which
/// holds the description (its parameters tell what the title's `SetGraphicsRoot*` calls
/// set).
#[repr(C)]
pub struct RootSignature {
    object: crate::object::Object,
    pub blob: Vec<u8>,
    pub deserializer: windows::Win32::Graphics::Direct3D12::ID3D12VersionedRootSignatureDeserializer,
}

const ROOT_SIGNATURE_IID: crate::object::Iid = crate::object::iid_of(
    <windows::Win32::Graphics::Direct3D12::ID3D12RootSignature as windows::core::Interface>::IID,
);

fn answers(iid: &crate::object::Iid) -> bool {
    *iid == ROOT_SIGNATURE_IID
        || crate::object::BASE_IIDS.contains(iid)
        || *iid
            == crate::object::iid_of(
                <windows::Win32::Graphics::Direct3D12::ID3D12DeviceChild as windows::core::Interface>::IID,
            )
}

impl RootSignature {
    /// The description, as the title wrote it.
    pub fn desc(&self) -> Option<&D3D12_VERSIONED_ROOT_SIGNATURE_DESC> {
        // SAFETY: the deserializer owns the description and lives as long as `self`.
        unsafe { self.deserializer.GetUnconvertedRootSignatureDesc().as_ref() }
    }

    /// How many descriptors the table at root parameter `index` spans from its start: `Some(0)`
    /// for a parameter that is no table, `None` for an unbounded table.
    pub fn table_span(&self, index: u32) -> Option<u32> {
        use windows::Win32::Graphics::Direct3D12::D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        const APPEND: u32 = u32::MAX;
        let d = self.desc()?;
        // (offset, count) of each range.
        let ranges: Vec<(u32, u32)> = match d.Version.0 {
            // SAFETY: the version says which description the union holds; the arrays are the
            // deserializer's, of the counts it gives.
            1 => unsafe {
                let v = d.Anonymous.Desc_1_0;
                if index >= v.NumParameters {
                    return Some(0);
                }
                let p = &*v.pParameters.add(index as usize);
                if p.ParameterType != D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE {
                    return Some(0);
                }
                let t = p.Anonymous.DescriptorTable;
                std::slice::from_raw_parts(t.pDescriptorRanges, t.NumDescriptorRanges as usize)
                    .iter()
                    .map(|r| (r.OffsetInDescriptorsFromTableStart, r.NumDescriptors))
                    .collect()
            },
            // SAFETY: as above; 1.1 and 1.2 lay out their parameters alike.
            2 | 3 => unsafe {
                let v = d.Anonymous.Desc_1_1;
                if index >= v.NumParameters {
                    return Some(0);
                }
                let p = &*v.pParameters.add(index as usize);
                if p.ParameterType != D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE {
                    return Some(0);
                }
                let t = p.Anonymous.DescriptorTable;
                std::slice::from_raw_parts(t.pDescriptorRanges, t.NumDescriptorRanges as usize)
                    .iter()
                    .map(|r| (r.OffsetInDescriptorsFromTableStart, r.NumDescriptors))
                    .collect()
            },
            _ => return None,
        };
        let mut next = 0u32;
        let mut span = 0u32;
        for (offset, count) in ranges {
            if count == u32::MAX {
                return None;
            }
            let start = if offset == APPEND { next } else { offset };
            next = start.saturating_add(count);
            span = span.max(next);
        }
        Some(span)
    }
}

/// Device method `CreateRootSignature(nodes, blob, size, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create(
    _device: crate::object::This,
    _nodes: u32,
    blob: *const u8,
    size: usize,
    iid: *const crate::object::Iid,
    out: *mut crate::object::This,
) -> HRESULT {
    if blob.is_null() || size == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title's blob, `size` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(blob, size) }.to_vec();
    use windows::Win32::Graphics::Direct3D12::{
        D3D12CreateVersionedRootSignatureDeserializer, ID3D12VersionedRootSignatureDeserializer,
    };
    use windows::core::Interface;
    let mut made: Option<ID3D12VersionedRootSignatureDeserializer> = None;
    // SAFETY: a plain D3D12 call over the copy; `made` is laid out as the interface pointer.
    let asked = unsafe {
        D3D12CreateVersionedRootSignatureDeserializer(
            bytes.as_ptr().cast(),
            bytes.len(),
            &ID3D12VersionedRootSignatureDeserializer::IID,
            (&raw mut made).cast(),
        )
    };
    let deserializer = match (asked, made) {
        (Ok(()), Some(d)) => d,
        (Err(e), _) => {
            tracing::warn!(size, error = %e, "the PC's deserializer refused a root signature");
            return e.code().0;
        }
        (Ok(()), None) => return crate::object::E_FAIL,
    };
    let signature = Box::new(RootSignature {
        object: crate::object::Object::new(&FUNCTIONS),
        blob: bytes,
        deserializer,
    });
    static MADE: AtomicU64 = AtomicU64::new(0);
    if MADE.fetch_add(1, Ordering::Relaxed) < 4
        && let Some(d) = signature.desc()
    {
        // SAFETY: every version starts with the 1.0 fields.
        let v = unsafe { d.Anonymous.Desc_1_0 };
        tracing::info!(
            version = d.Version.0,
            parameters = v.NumParameters,
            static_samplers = v.NumStaticSamplers,
            flags = format_args!("{:#x}", v.Flags.0),
            "root signature"
        );
    }
    crate::object::hand_out(crate::object::ROOT_SIGNATURE, signature, iid, out, answers)
}

extern "system" fn query_interface(
    this: crate::object::This,
    iid: *const crate::object::Iid,
    out: *mut crate::object::This,
) -> HRESULT {
    crate::object::answer(crate::object::ROOT_SIGNATURE, this, iid, out, answers)
}

extern "system" fn release(this: crate::object::This) -> u32 {
    crate::object::release_boxed::<RootSignature>(this)
}

static FUNCTIONS: crate::object::Table = {
    let mut t = missing_table!(crate::object::ROOT_SIGNATURE);
    t.0[0] = query_interface as *const ();
    t.0[1] = crate::object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = crate::device::parent as *const ();
    t
};

/// A flags field as its bits.
trait Bits {
    fn cast_signed_mut(&mut self) -> &mut u32;
}

impl Bits for i32 {
    fn cast_signed_mut(&mut self) -> &mut u32 {
        // SAFETY: the same size and alignment; any bits are valid in both.
        unsafe { &mut *(self as *mut i32).cast::<u32>() }
    }
}
