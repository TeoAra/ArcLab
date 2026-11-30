//! What every console graphics object starts with, and the tables of methods ArcLab has not
//! written yet.
//!
//! A console object begins with a pointer to its function table, a word of bits (the device
//! index in bits 0-2) and a reference count: 16 bytes, which the title's inlined code reads
//! (layout from the VIctory projects' notes). Tables begin with IUnknown's three methods.
//! Every slot ArcLab has not written logs the object, the slot's byte offset and its first
//! arguments, and fails: a run shows what to write next.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::{ID3D12DeviceChild, ID3D12Object, ID3D12Pageable};
use windows::core::{GUID, IUnknown, Interface};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const S_FALSE: HRESULT = 1;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;

/// An interface id, in memory order.
pub type Iid = [u8; 16];

/// An interface id from its text form's fields.
pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Iid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
    ]
}

/// An interface id from the PC headers (the `windows` crate's).
pub const fn iid_of(g: GUID) -> Iid {
    guid(g.data1, g.data2, g.data3, g.data4)
}

/// `IUnknown` and `ID3D12Object`: every console graphics object answers to them.
pub const BASE_IIDS: [Iid; 2] = [iid_of(IUnknown::IID), iid_of(ID3D12Object::IID)];
/// What a pageable device child (a queue, a heap, a resource...) answers to besides its own
/// interface.
pub const PAGEABLE_IIDS: [Iid; 4] = [
    BASE_IIDS[0],
    BASE_IIDS[1],
    iid_of(ID3D12DeviceChild::IID),
    iid_of(ID3D12Pageable::IID),
];

/// An interface id as text.
pub fn guid_text(g: &Iid) -> String {
    let a = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let b = u16::from_le_bytes([g[4], g[5]]);
    let c = u16::from_le_bytes([g[6], g[7]]);
    let d: String = g[8..].iter().map(|x| format!("{x:02x}")).collect();
    format!("{a:08x}-{b:04x}-{c:04x}-{}-{}", &d[..4], &d[4..])
}

/// The header every console graphics object starts with (16 bytes).
#[repr(C)]
pub struct Object {
    functions: *const *const (),
    /// Device index (bits 0-2) and bookkeeping bits; all zero.
    bits: u32,
    refs: AtomicU32,
}
// SAFETY: the table is static and immutable; the count is atomic.
unsafe impl Sync for Object {}

impl Object {
    pub const fn new(table: &'static Table) -> Self {
        Object {
            functions: table.0.as_ptr(),
            bits: 0,
            refs: AtomicU32::new(1),
        }
    }
}
const _: () = assert!(size_of::<Object>() == 16);

/// A pointer to a console object, as title code passes it.
pub type This = *const Object;

/// Slots in a table: room for every method the console's device has (up to 0x5f8).
pub const SLOTS: usize = 192;

/// A function table.
#[repr(transparent)]
pub struct Table(pub [*const (); SLOTS]);
// SAFETY: function addresses only.
unsafe impl Sync for Table {}

pub(crate) extern "system" fn add_ref(this: This) -> u32 {
    // SAFETY: `this` is one of ArcLab's objects.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

/// `Release` for objects that live as long as the process (the device).
pub(crate) extern "system" fn release(this: This) -> u32 {
    // SAFETY: as above.
    let refs = &unsafe { &*this }.refs;
    refs.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
        .map_or(0, |n| n - 1)
}

/// `Release` for objects ArcLab boxed and handed out ([`hand_out`]): the last release frees
/// the object.
pub(crate) fn release_boxed<T>(this: This) -> u32 {
    // SAFETY: `this` is a boxed `T`, which starts with its `Object`.
    let refs = &unsafe { &*this }.refs;
    match refs.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)) {
        Ok(1) => {
            // SAFETY: the last reference to the box `hand_out` leaked.
            drop(unsafe { Box::from_raw(this.cast::<T>().cast_mut()) });
            0
        }
        Ok(n) => n - 1,
        Err(_) => {
            tracing::warn!(
                this = format_args!("{:#x}", this as usize),
                "an object released once too often"
            );
            0
        }
    }
}

/// Hands the new object `object` (a `#[repr(C)]` type that starts with its [`Object`]) to the
/// title as the interface `iid`, if `answers` says it answers to it; drops it otherwise.
pub(crate) fn hand_out<T>(
    kind: usize,
    object: Box<T>,
    iid: *const Iid,
    out: *mut This,
    answers: impl Fn(&Iid) -> bool,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null; the title's id and out pointer.
    let (id, out) = unsafe { (&*iid, &mut *out) };
    if !answers(id) {
        tracing::warn!(
            object = KINDS[kind],
            interface = guid_text(id),
            "a new object asked for as an interface ArcLab has not written"
        );
        *out = std::ptr::null();
        return E_NOINTERFACE;
    }
    *out = Box::into_raw(object).cast::<Object>().cast_const();
    S_OK
}

/// `SetName(name)`, method 6 of every Direct3D object: accepted; the first names are in the log
/// (the title and its libraries name what their objects are for).
pub(crate) extern "system" fn set_name(this: This, name: *const u16) -> HRESULT {
    static TOLD: AtomicU32 = AtomicU32::new(0);
    if !name.is_null() && TOLD.fetch_add(1, Ordering::Relaxed) < 32 {
        let mut len = 0;
        // SAFETY: the title passes a NUL-terminated name; at most 128 units are read.
        while len < 128 && unsafe { *name.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: the `len` units just read.
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) });
        tracing::info!(
            this = format_args!("{:#x}", this as usize),
            name = text,
            "an object's name"
        );
    }
    S_OK
}

/// `QueryInterface`: `this`, counted, when `answers` says the object answers to `iid`.
pub(crate) fn answer(
    kind: usize,
    this: This,
    iid: *const Iid,
    out: *mut This,
    answers: impl Fn(&Iid) -> bool,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null; the title's id and out pointer.
    let (id, out) = unsafe { (&*iid, &mut *out) };
    if answers(id) {
        add_ref(this);
        *out = this;
        return S_OK;
    }
    tracing::warn!(
        object = KINDS[kind],
        interface = guid_text(id),
        "asked for an interface ArcLab has not written"
    );
    *out = std::ptr::null();
    E_NOINTERFACE
}

/// Kinds of objects, for the log.
pub const DEVICE: usize = 0;
pub const QUEUE: usize = 1;
pub const FENCE: usize = 2;
pub const ALLOCATOR: usize = 3;
pub const LIST: usize = 4;
pub const DXGI_DEVICE: usize = 5;
pub const ADAPTER: usize = 6;
pub const FACTORY: usize = 7;
pub const OUTPUT: usize = 8;
pub const RESOURCE: usize = 9;
pub const DESCRIPTOR_HEAP: usize = 10;
pub const QUERY_HEAP: usize = 11;
pub const COMMAND_SIGNATURE: usize = 12;
pub const ROOT_SIGNATURE: usize = 13;
pub const PIPELINE: usize = 14;
const KINDS: [&str; 15] = [
    "device",
    "command queue",
    "fence",
    "command allocator",
    "command list",
    "DXGI device",
    "DXGI adapter",
    "DXGI factory",
    "DXGI output",
    "resource",
    "descriptor heap",
    "query heap",
    "command signature",
    "root signature",
    "pipeline",
];

/// Calls of each method not written yet, by object kind and slot.
static MISSING_CALLS: [[AtomicU32; SLOTS]; KINDS.len()] =
    [const { [const { AtomicU32::new(0) }; SLOTS] }; KINDS.len()];

/// A method not written yet: logs it and fails. Each one is in the log on its first four
/// calls, then on every call whose number is a power of two (with that number), so that a
/// method the title calls every frame shows how often without filling the log.
pub extern "system" fn missing<const KIND: usize, const SLOT: usize>(
    this: usize,
    a: usize,
    b: usize,
    c: usize,
) -> HRESULT {
    let calls = MISSING_CALLS[KIND][SLOT].fetch_add(1, Ordering::Relaxed) + 1;
    if calls <= 4 || calls.is_power_of_two() {
        tracing::warn!(
            object = KINDS[KIND],
            offset = format_args!("{:#x}", SLOT * 8),
            method = crate::names::name(KIND, SLOT),
            calls,
            this = format_args!("{this:#x}"),
            a = format_args!("{a:#x}"),
            b = format_args!("{b:#x}"),
            c = format_args!("{c:#x}"),
            "a console graphics method ArcLab has not written yet"
        );
    }
    E_NOTIMPL
}

/// A table of [`missing`] for every slot of objects of `KIND`.
macro_rules! missing_table {
    ($kind:expr) => {
        missing_table!(@ $kind; 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89 90 91 92 93 94 95 96 97 98 99 100 101 102 103 104 105 106 107 108 109 110 111 112 113 114 115 116 117 118 119 120 121 122 123 124 125 126 127 128 129 130 131 132 133 134 135 136 137 138 139 140 141 142 143 144 145 146 147 148 149 150 151 152 153 154 155 156 157 158 159 160 161 162 163 164 165 166 167 168 169 170 171 172 173 174 175 176 177 178 179 180 181 182 183 184 185 186 187 188 189 190 191 )
    };
    (@ $kind:expr; $($n:literal)*) => {
        $crate::object::Table([$($crate::object::missing::<{ $kind }, $n> as *const ()),*])
    };
}
pub(crate) use missing_table;
