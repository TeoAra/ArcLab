//! The DXGI side of the console's device: one adapter with one output, reached from the
//! device by `QueryInterface`, as on the console (on PC a Direct3D 12 device has no DXGI
//! device). The objects live as long as the process; their tables follow the PC interfaces'
//! order: IUnknown, `IDXGIObject` (`GetParent` at 6), then each interface's methods.

use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIAdapter1, IDXGIAdapter2, IDXGIDevice, IDXGIDevice1, IDXGIDevice2, IDXGIFactory,
    IDXGIFactory1, IDXGIFactory2, IDXGIOutput,
};
use windows::core::Interface;

use crate::device;
use crate::object::{
    self, ADAPTER, BASE_IIDS, DXGI_DEVICE, FACTORY, HRESULT, Iid, OUTPUT, Object, Table, This, iid_of,
    missing_table,
};

/// `DXGI_ERROR_NOT_FOUND`: no such adapter or output.
const NOT_FOUND: HRESULT = 0x887A_0002_u32 as i32;

const DEVICE_IIDS: [Iid; 3] = [
    iid_of(IDXGIDevice::IID),
    iid_of(IDXGIDevice1::IID),
    iid_of(IDXGIDevice2::IID),
];
const ADAPTER_IIDS: [Iid; 3] = [
    iid_of(IDXGIAdapter::IID),
    iid_of(IDXGIAdapter1::IID),
    iid_of(IDXGIAdapter2::IID),
];
const FACTORY_IIDS: [Iid; 3] = [
    iid_of(IDXGIFactory::IID),
    iid_of(IDXGIFactory1::IID),
    iid_of(IDXGIFactory2::IID),
];
const OUTPUT_IIDS: [Iid; 1] = [iid_of(IDXGIOutput::IID)];

static DEVICE_OBJECT: Object = Object::new(&DEVICE_FUNCTIONS);
static ADAPTER_OBJECT: Object = Object::new(&ADAPTER_FUNCTIONS);
static FACTORY_OBJECT: Object = Object::new(&FACTORY_FUNCTIONS);
static OUTPUT_OBJECT: Object = Object::new(&OUTPUT_FUNCTIONS);

/// The DXGI device, as the device's `QueryInterface` hands it out.
pub(crate) fn dxgi_device() -> This {
    &raw const DEVICE_OBJECT
}

/// Whether `iid` names the DXGI device.
pub(crate) fn is_dxgi_device(iid: &Iid) -> bool {
    DEVICE_IIDS.contains(iid)
}

fn is(known: &[Iid]) -> impl Fn(&Iid) -> bool + '_ {
    move |iid| known.contains(iid) || BASE_IIDS.contains(iid)
}

/// An enumeration's end: nothing, and `DXGI_ERROR_NOT_FOUND`.
fn not_found(out: *mut This) -> HRESULT {
    // SAFETY: the title's out pointer (null is tolerated).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = std::ptr::null();
    }
    NOT_FOUND
}

/// The DXGI device also answers for the Direct3D 12 device.
extern "system" fn device_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    // SAFETY: the title's id (null is refused by `answer`).
    if let Some(id) = unsafe { iid.as_ref() }
        && device::is_device(id)
    {
        return object::answer(DXGI_DEVICE, device::device(), iid, out, device::is_device);
    }
    object::answer(DXGI_DEVICE, this, iid, out, is(&DEVICE_IIDS))
}

/// `GetParent` and `GetAdapter`: the adapter.
extern "system" fn device_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(ADAPTER, &raw const ADAPTER_OBJECT, iid, out, is(&ADAPTER_IIDS))
}
extern "system" fn device_adapter(_: This, out: *mut This) -> HRESULT {
    object::answer(
        ADAPTER,
        &raw const ADAPTER_OBJECT,
        &ADAPTER_IIDS[0],
        out,
        is(&ADAPTER_IIDS),
    )
}

extern "system" fn adapter_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(ADAPTER, this, iid, out, is(&ADAPTER_IIDS))
}
/// `GetParent`: the factory.
extern "system" fn adapter_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(FACTORY, &raw const FACTORY_OBJECT, iid, out, is(&FACTORY_IIDS))
}
/// `EnumOutputs`: the one output.
extern "system" fn adapter_outputs(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return not_found(out);
    }
    object::answer(
        OUTPUT,
        &raw const OUTPUT_OBJECT,
        &OUTPUT_IIDS[0],
        out,
        is(&OUTPUT_IIDS),
    )
}

extern "system" fn factory_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(FACTORY, this, iid, out, is(&FACTORY_IIDS))
}
/// `EnumAdapters` and `EnumAdapters1`: the one adapter.
extern "system" fn factory_adapters(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return not_found(out);
    }
    object::answer(
        ADAPTER,
        &raw const ADAPTER_OBJECT,
        &ADAPTER_IIDS[0],
        out,
        is(&ADAPTER_IIDS),
    )
}

extern "system" fn output_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(OUTPUT, this, iid, out, is(&OUTPUT_IIDS))
}
/// `GetParent`: the adapter.
extern "system" fn output_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(ADAPTER, &raw const ADAPTER_OBJECT, iid, out, is(&ADAPTER_IIDS))
}

/// A display mode as the console lists it: size, refresh rate (numerator, denominator),
/// format, scanline order, scaling, flags (the VIctory projects' notes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Mode {
    width: u32,
    height: u32,
    refresh: [u32; 2],
    format: u32,
    scanlines: u32,
    scaling: u32,
    flags: u32,
}
const _: () = assert!(size_of::<Mode>() == 32);

/// `DXGI_ERROR_MORE_DATA`: the title's list has no room for every mode.
const MORE_DATA: HRESULT = 0x887A_0003_u32 as i32;

/// The highest refresh rate ArcLab lists. A console lists the modes of the television it is
/// plugged into, and the title allows frame intervals the rate allows; on a B580 the title's
/// frames take longer than its own 33 ms interval for now, so rates above 60 would only let
/// it ask for more frames than it can make.
const MOST_HERTZ: u32 = 60;

/// The PC display's current size and refresh rate: the B580's first output's, or the primary
/// display's when no screen hangs off the B580.
fn host_mode() -> (u32, u32, u32) {
    static MODE: std::sync::OnceLock<(u32, u32, u32)> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
        use windows::core::PCWSTR;
        // SAFETY: plain DXGI calls on the opened adapter.
        let name = crate::adapter::host()
            .ok()
            .and_then(|h| unsafe { h.adapter.EnumOutputs(0) }.ok())
            .and_then(|o| unsafe { o.GetDesc() }.ok())
            .map(|d| d.DeviceName);
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let device = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
        // SAFETY: `mode` is a DEVMODEW of its stated size; `device` is null or a display's
        // name, terminated.
        let found = unsafe { EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
        let (width, height, hertz) = if found && mode.dmPelsWidth > 0 {
            (
                mode.dmPelsWidth,
                mode.dmPelsHeight,
                mode.dmDisplayFrequency.max(1),
            )
        } else {
            (1920, 1080, 60)
        };
        tracing::info!(
            width,
            height,
            hertz,
            on_the_b580 = name.is_some(),
            listed_hertz = hertz.min(MOST_HERTZ),
            "the display, as the console's output lists it"
        );
        (width, height, hertz.min(MOST_HERTZ))
    })
}

/// The console's output method that lists display modes `(format, flags, count, modes)`: the
/// PC display's, one mode. With no list, only the count.
extern "system" fn modes(_: This, _format: u32, _flags: u32, count: *mut u32, out: *mut Mode) -> HRESULT {
    // SAFETY: the title's count (null is refused).
    let Some(count) = (unsafe { count.as_mut() }) else {
        return object::E_INVALIDARG;
    };
    if out.is_null() {
        *count = 1;
        return object::S_OK;
    }
    if *count < 1 {
        return MORE_DATA;
    }
    *count = 1;
    let (width, height, hertz) = host_mode();
    let mode = Mode {
        width,
        height,
        refresh: [hertz, 1],
        format: 0,
        scanlines: 1, // progressive
        scaling: 0,
        flags: 0,
    };
    // SAFETY: checked non-null; the title's room for at least one mode.
    unsafe { out.write(mode) };
    object::S_OK
}

/// The objects live as long as the process: their counts are not kept.
extern "system" fn kept(_: This) -> u32 {
    1
}

static DEVICE_FUNCTIONS: Table = {
    let mut t = missing_table!(DXGI_DEVICE);
    t.0[0] = device_query as *const ();
    t.0[1] = kept as *const ();
    t.0[2] = kept as *const ();
    t.0[6] = device_parent as *const ();
    t.0[7] = device_adapter as *const ();
    t
};
static ADAPTER_FUNCTIONS: Table = {
    let mut t = missing_table!(ADAPTER);
    t.0[0] = adapter_query as *const ();
    t.0[1] = kept as *const ();
    t.0[2] = kept as *const ();
    t.0[6] = adapter_parent as *const ();
    t.0[7] = adapter_outputs as *const ();
    t
};
static FACTORY_FUNCTIONS: Table = {
    let mut t = missing_table!(FACTORY);
    t.0[0] = factory_query as *const ();
    t.0[1] = kept as *const ();
    t.0[2] = kept as *const ();
    t.0[7] = factory_adapters as *const ();
    t.0[12] = factory_adapters as *const ();
    t
};
static OUTPUT_FUNCTIONS: Table = {
    let mut t = missing_table!(OUTPUT);
    t.0[0] = output_query as *const ();
    t.0[1] = kept as *const ();
    t.0[2] = kept as *const ();
    t.0[6] = output_parent as *const ();
    t.0[21] = modes as *const (); // 0xa8
    t
};
