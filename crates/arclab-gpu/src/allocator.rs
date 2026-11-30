//! Command allocators: each is an allocator of the same type on the B580.
//!
//! On the console an allocator holds the memory the title's command lists are written into.
//! ArcLab's lists record into B580 command lists, so a console allocator is a B580 allocator
//! that those lists record from; the title resets it, as the PC's rules also require, once
//! its fences say the card is done with what it holds.
//!
//! The table: IUnknown, `ID3D12Object`, `GetDevice`, `Reset`, then a console method (an
//! allocation callback, the VIctory projects' notes say).

use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE, ID3D12CommandAllocator};
use windows::core::Interface;

use crate::object::{
    self, ALLOCATOR, E_FAIL, HRESULT, Iid, Object, PAGEABLE_IIDS, S_OK, Table, This, iid_of, missing_table,
};
use crate::{adapter, device};

/// `ID3D12CommandAllocator`.
const ALLOCATOR_IID: Iid = iid_of(ID3D12CommandAllocator::IID);

fn answers(iid: &Iid) -> bool {
    *iid == ALLOCATOR_IID || PAGEABLE_IIDS.contains(iid)
}

/// A console command allocator.
#[repr(C)]
pub struct Allocator {
    object: Object,
    /// The type of the lists it holds.
    pub kind: u32,
    /// The B580 allocator.
    pub host: ID3D12CommandAllocator,
}

/// The allocator `this` is.
pub(crate) fn of<'a>(this: This) -> &'a Allocator {
    // SAFETY: the title passes its allocators where allocators go.
    unsafe { &*this.cast::<Allocator>() }
}

/// Device method `CreateCommandAllocator(kind, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create(_device: This, kind: u32, iid: *const Iid, out: *mut This) -> HRESULT {
    let Ok(card) = adapter::host() else {
        return E_FAIL;
    };
    // SAFETY: a plain D3D12 call.
    let host = match unsafe {
        card.device
            .CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE(kind as i32))
    } {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(kind, error = %e, "the B580 made no command allocator for the title's");
            return e.code().0;
        }
    };
    tracing::debug!(kind, "command allocator");
    let allocator = Box::new(Allocator {
        object: Object::new(&FUNCTIONS),
        kind,
        host,
    });
    object::hand_out(ALLOCATOR, allocator, iid, out, answers)
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(ALLOCATOR, this, iid, out, answers)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}

/// `Reset`: the B580 allocator's memory is used again.
extern "system" fn reset(this: This) -> HRESULT {
    // SAFETY: a plain D3D12 call.
    match unsafe { of(this).host.Reset() } {
        Ok(()) => S_OK,
        Err(e) => {
            tracing::warn!(error = %e, "the B580 did not reset a command allocator");
            e.code().0
        }
    }
}

/// The console's allocator method 0x48: a routine of the title's and its context, which the
/// console's command memory calls (an allocation callback, the VIctory projects' notes say).
/// ArcLab's lists record into B580 lists, whose memory is the B580 allocator's, so the
/// routine has nothing to be called for; it is accepted, and the first is in the log.
extern "system" fn allocation_callback(_this: This, routine: usize, context: usize) -> HRESULT {
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| {
        tracing::info!(
            routine = format_args!("{routine:#x}"),
            context = format_args!("{context:#x}"),
            "a command allocator's allocation callback, not called (B580 allocators hold the lists' memory)"
        )
    });
    S_OK
}

/// The allocator's table: what ArcLab has written, then [`object::missing`] everywhere else.
static FUNCTIONS: Table = {
    let mut t = missing_table!(ALLOCATOR);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t.0[8] = reset as *const ();
    t.0[9] = allocation_callback as *const (); // 0x48
    t
};
