//! `d3d12_xs.dll`: the console's Direct3D 12, the parts that come before a device.

use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

use crate::hresult::{E_INVALIDARG, S_OK};
use crate::note;

/// What `D3D12ConfigureVirtualMemoryX` takes and fills in (32 bytes; layout from the
/// VIctory projects' notes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VirtualMemoryConfiguration {
    pub flags: u32,
    /// The GPU page table's size, in 4 MiB pages.
    pub page_table_pages: u32,
    /// Memory kept across title processes for the frame buffer.
    pub preserved_bytes: u32,
    _reserved: u32,
    /// Out: the range graphics virtual addresses fall in.
    pub lowest: u64,
    pub highest: u64,
}
const _: () = assert!(size_of::<VirtualMemoryConfiguration>() == 0x20);

/// `D3D12ConfigureVirtualMemoryX`: the title says how big the GPU's page table and the
/// preserved frame-buffer memory should be, and learns where graphics addresses lie. The
/// first function the title needs that only the console has (milestone 1's run stopped at
/// it, inside the title's static constructors).
///
/// On the console the CPU and the GPU share addresses, and so does the title's view of
/// ArcLab: the graphics address range is the process's user space. The sizes are for
/// console structures that do not exist here; they are noted, not used.
///
/// # Safety
/// `config` is null or points to the title's configuration.
pub unsafe extern "system" fn configure_virtual_memory(config: *mut VirtualMemoryConfiguration) -> i32 {
    // SAFETY: as the caller passes it.
    let Some(config) = (unsafe { config.as_mut() }) else {
        note("d3d12_xs D3D12ConfigureVirtualMemoryX: no configuration".into());
        return E_INVALIDARG;
    };
    let (lowest, highest) = user_space();
    note(format!(
        "d3d12_xs D3D12ConfigureVirtualMemoryX: flags {:#x}, page table {} x 4 MiB, preserved {} bytes; graphics addresses {lowest:#x}-{highest:#x}",
        config.flags, config.page_table_pages, config.preserved_bytes
    ));
    config.lowest = lowest;
    config.highest = highest;
    S_OK
}

/// The lowest and highest address a process can use.
fn user_space() -> (u64, u64) {
    let mut info = SYSTEM_INFO::default();
    // SAFETY: a valid out pointer.
    unsafe { GetSystemInfo(&mut info) };
    (
        info.lpMinimumApplicationAddress as u64,
        info.lpMaximumApplicationAddress as u64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_in_the_graphics_address_range() {
        let mut config = VirtualMemoryConfiguration {
            flags: 1,
            page_table_pages: 64,
            ..Default::default()
        };
        // SAFETY: a valid configuration.
        assert_eq!(unsafe { configure_virtual_memory(&mut config) }, S_OK);
        assert!(config.lowest > 0 && config.highest > config.lowest);
        assert_eq!(config.page_table_pages, 64);
        // SAFETY: null is refused, not read.
        assert_eq!(
            unsafe { configure_virtual_memory(std::ptr::null_mut()) },
            E_INVALIDARG
        );
    }
}
