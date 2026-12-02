//! Fences: a value in memory that the title reads, moved by a fence on the B580.
//!
//! A console fence is a 64-bit value in memory: the GPU writes it when it gets past a
//! signal, and the title reads it straight from memory at the address the fence gives, as
//! well as through `GetCompletedValue` (the VIctory projects' notes). ArcLab keeps that value
//! right after the object header, at the address it gives, and pairs it with a fence on the
//! B580. The title's queues will signal and wait on the B580 fence on the card's own timeline,
//! so the processor does not wait for the card between submissions, and the value in memory
//! follows the B580 fence.
//!
//! The table: IUnknown, `ID3D12Object`, `GetDevice`, `ID3D12Fence`'s three methods,
//! `ID3D12Fence1`'s `GetCreationFlags`, then the console's method for the value's address.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence, ID3D12Fence1};
use windows::core::Interface;

use crate::object::{
    self, E_FAIL, FENCE, HRESULT, Iid, Object, PAGEABLE_IIDS, S_OK, Table, This, iid_of, missing_table,
};
use crate::{adapter, device};

/// `ID3D12Fence` and `ID3D12Fence1`.
const FENCE_IIDS: [Iid; 2] = [iid_of(ID3D12Fence::IID), iid_of(ID3D12Fence1::IID)];

fn answers(iid: &Iid) -> bool {
    FENCE_IIDS.contains(iid) || PAGEABLE_IIDS.contains(iid)
}

/// A console fence.
#[repr(C)]
pub struct Fence {
    object: Object,
    /// The value the title reads, here and at the address [`value_address`] gives.
    value: AtomicU64,
    /// The title's creation flags, given back as they came.
    flags: u32,
    /// The B580 fence.
    pub(crate) host: ID3D12Fence,
}
const _: () = assert!(std::mem::offset_of!(Fence, value) == 0x10);

/// The title's fences by the address of their value in memory, for the values its lists write
/// there ([`list_wrote`]).
static BY_VALUE: LazyLock<Mutex<HashMap<u64, usize>>> = LazyLock::new(Default::default);

impl Drop for Fence {
    fn drop(&mut self) {
        BY_VALUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&((&raw const self.value) as u64));
    }
}

/// The value in memory of the title's fence `this`.
pub(crate) fn memory_value(this: This) -> u64 {
    of(this).map_or(0, |f| f.value.load(Ordering::Acquire))
}

/// A list wrote `value` at `address` when its work was done (`watch.rs`). When that is a
/// fence's value, the B580 fence does not follow it: what waits on the B580 fence (a queue's
/// `Wait`, `SetEventOnCompletion`) waits on. Logged for now.
pub(crate) fn list_wrote(address: u64, value: u64) {
    let by = BY_VALUE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&at) = by.get(&address) else {
        return;
    };
    // SAFETY: a live fence: a fence leaves the map when it is dropped, under this lock.
    let fence = unsafe { &*(at as *const Fence) };
    // SAFETY: a plain D3D12 call.
    let reached = unsafe { fence.host.GetCompletedValue() };
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            n,
            fence = format_args!("{at:#x}"),
            value,
            b580_fence = reached,
            "a list wrote a title fence's value in memory; its B580 fence does not follow"
        );
    }
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only, with a fence.
    unsafe { &*this.cast::<Fence>() }
}

/// The fence `this` is: the title passes its fences where fences go.
pub(crate) fn of<'a>(this: This) -> Option<&'a Fence> {
    // SAFETY: as above; null is no fence.
    unsafe { this.cast::<Fence>().as_ref() }
}

/// The B580 fence of `this` has reached `value`: so has the value in memory, unless it is
/// already further (the processor may have signaled it past).
pub(crate) fn reached(this: This, value: u64) {
    if let Some(f) = of(this) {
        f.value.fetch_max(value, Ordering::AcqRel);
    }
}

/// Device method `CreateFence(initial, flags, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create(
    _device: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Ok(card) = adapter::host() else {
        return E_FAIL;
    };
    // The title's flags are the console's; the B580 fence needs none (it is not shared).
    // SAFETY: a plain D3D12 call.
    let host = match unsafe {
        card.device
            .CreateFence::<ID3D12Fence>(initial, D3D12_FENCE_FLAG_NONE)
    } {
        Ok(f) => f,
        Err(e) => {
            tracing::error!(initial, flags, error = %e, "the B580 made no fence for the title's");
            return e.code().0;
        }
    };
    tracing::debug!(initial, flags = format_args!("{flags:#x}"), "fence");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        host,
    });
    BY_VALUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((&raw const fence.value) as u64, &raw const *fence as usize);
    object::hand_out(FENCE, fence, iid, out, answers)
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(FENCE, this, iid, out, answers)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}

/// `GetCompletedValue`: where the B580 fence has got to. The value in memory follows it, and
/// may be ahead of it when the processor signaled the fence.
extern "system" fn completed_value(this: This) -> u64 {
    let fence = fence(this);
    // SAFETY: a plain D3D12 call.
    let done = unsafe { fence.host.GetCompletedValue() };
    fence.value.fetch_max(done, Ordering::AcqRel).max(done)
}

/// `SetEventOnCompletion(value, event)`: the B580 fence sets the event, or, with no event,
/// the call returns once the fence gets there.
extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    crate::stall::waits(None, 0, &fence(this).host, value, Some(this), "a title fence");
    // SAFETY: a plain D3D12 call with the title's event.
    match unsafe { fence(this).host.SetEventOnCompletion(value, HANDLE(event)) } {
        Ok(()) => S_OK,
        Err(e) => e.code().0,
    }
}

/// `Signal(value)` from the processor: the value in memory first, so that a thread the B580
/// fence wakes reads it there.
extern "system" fn signal(this: This, value: u64) -> HRESULT {
    let fence = fence(this);
    fence.value.store(value, Ordering::Release);
    // SAFETY: a plain D3D12 call.
    match unsafe { fence.host.Signal(value) } {
        Ok(()) => S_OK,
        Err(e) => e.code().0,
    }
}

/// `GetCreationFlags` (`ID3D12Fence1`).
extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}

/// The console's method for the address of the value: the title reads the value there.
extern "system" fn value_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// The fence's table: what ArcLab has written, then [`object::missing`] everywhere else.
static FUNCTIONS: Table = {
    let mut t = missing_table!(FENCE);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t.0[8] = completed_value as *const ();
    t.0[9] = set_event_on_completion as *const ();
    t.0[10] = signal as *const ();
    t.0[11] = creation_flags as *const ();
    t.0[12] = value_address as *const ();
    t
};
