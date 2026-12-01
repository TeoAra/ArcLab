//! The title's output size: Full HD on the B580 unless `ARCLAB_OUTPUT` asks for another.
//!
//! The title draws its frames at its output size and presents them at it. That size comes from
//! its own settings (`video/resolutionFullscreen`), and on ArcLab its back buffers came out
//! 3840x2160: four times the pixels of the target machine's screen, for a card that is short of
//! time already. Where the title applies the size, and the check that follows it, are in the
//! VIctory projects' notes (game_scarlett_master.exe 1.0.2.1, image offsets):
//!
//! - +0x22434a0 applies the settings: from +0x224352b it hands their width and height (the live
//!   settings at +0x204/+0x208) to +0x2478130, the one writer of the screen size
//!   (+0xa9438cc/+0xa9438d0), and calls +0xd8c3a0 when the height changes. The back buffers and
//!   the render size take that size. That block becomes: write the size asked for into the
//!   settings, then the title's own path (screen size set, +0xd8c3a0 when the height changed),
//!   so that everything reading the settings after it sees the same size.
//! - +0x247af25, after the back buffers are made in their pool: an `int3` unless under 2 MB of
//!   the pool is left. Sized for 3840x2160; at another size the check is jumped over.
//!
//! Each place is compared byte for byte first and left alone if it differs (another build of
//! the title), with a line in the log either way.

/// The sizes the title has display modes for (its own list).
pub const MODES: [(u32, u32); 5] = [(1280, 720), (1664, 936), (1920, 1080), (2560, 1440), (3840, 2160)];

/// The output size asked for: `ARCLAB_OUTPUT=<width>x<height>` (one of [`MODES`]), or
/// `ARCLAB_OUTPUT=title` for the title's own; 1920x1080 when unset.
pub fn asked() -> Option<(u32, u32)> {
    match std::env::var("ARCLAB_OUTPUT") {
        Err(_) => Some((1920, 1080)),
        Ok(v) if v.trim().eq_ignore_ascii_case("title") => None,
        Ok(v) => match parse(&v) {
            Some(size) => Some(size),
            None => {
                tracing::warn!(
                    value = v,
                    "ARCLAB_OUTPUT: not one of the title's modes; Full HD instead"
                );
                Some((1920, 1080))
            }
        },
    }
}

/// `<width>x<height>`, if it is one of the title's modes.
pub fn parse(spec: &str) -> Option<(u32, u32)> {
    let (w, h) = spec.trim().split_once(['x', 'X'])?;
    let size = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    MODES.contains(&size).then_some(size)
}

/// A place in the title's code: its image offset, and the bytes expected there.
pub struct Site {
    pub at: usize,
    pub what: &'static str,
    pub bytes: &'static [u8],
}

/// The screen size writer, the screen height, and what is called when the height changes.
const SET_SCREEN_SIZE: usize = 0x2478130;
const SCREEN_HEIGHT: usize = 0xa9438d0;
const HEIGHT_CHANGED: usize = 0xd8c3a0;

/// +0x224352b to +0x2243568: the settings' size handed to the screen size.
pub const APPLY: Site = Site {
    at: 0x224352b,
    what: "the settings' output size applied",
    bytes: &[
        0x8b, 0x0d, 0x9b, 0x03, 0x70, 0x08, // mov ecx, [screen width]
        0x8b, 0x86, 0x04, 0x02, 0x00, 0x00, // mov eax, [rsi+204h]
        0x39, 0xc1, 0x75, 0x0d, // cmp ecx, eax ; jne
        0x8b, 0x96, 0x08, 0x02, 0x00, 0x00, // mov edx, [rsi+208h]
        0xe8, 0xea, 0x4b, 0x23, 0x00, 0xeb, 0x20, // call set_screen_size ; jmp end
        0x8b, 0xbe, 0x08, 0x02, 0x00, 0x00, // mov edi, [rsi+208h]
        0x8b, 0x2d, 0x7c, 0x03, 0x70, 0x08, // mov ebp, [screen height]
        0x89, 0xc1, 0x89, 0xfa, // mov ecx, eax ; mov edx, edi
        0xe8, 0xd3, 0x4b, 0x23, 0x00, // call set_screen_size
        0x39, 0xfd, 0x74, 0x07, 0xb1, 0x01, // cmp ebp, edi ; je end ; mov cl, 1
        0xe8, 0x38, 0x8e, 0xb4, 0xfe, // call height_changed
    ],
};

/// +0x247af25: `cmp rax, 1FFFFFh ; jbe +1 ; int3`, the pool's left-over check.
pub const POOL_CHECK: Site = Site {
    at: 0x247af25,
    what: "the back buffer pool's left-over check",
    bytes: &[0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0x76, 0x01, 0xcc],
};

/// `rel32` from the end of an instruction at image offset `next` to `to`.
fn rel(to: usize, next: usize) -> [u8; 4] {
    ((to as i64 - next as i64) as i32).to_le_bytes()
}

/// The code for [`APPLY`] at `width` x `height`, as long as the title's.
pub fn apply_code(width: u32, height: u32) -> Vec<u8> {
    let at = APPLY.at;
    let end = APPLY.bytes.len();
    let mut c = Vec::with_capacity(end);
    c.push(0xb8); // mov eax, width
    c.extend(width.to_le_bytes());
    c.extend([0x89, 0x86, 0x04, 0x02, 0x00, 0x00]); // mov [rsi+204h], eax
    c.push(0xbf); // mov edi, height
    c.extend(height.to_le_bytes());
    c.extend([0x89, 0xbe, 0x08, 0x02, 0x00, 0x00]); // mov [rsi+208h], edi
    c.extend([0x8b, 0x2d]); // mov ebp, [screen height]
    c.extend(rel(SCREEN_HEIGHT, at + c.len() + 4));
    c.extend([0x89, 0xc1, 0x89, 0xfa]); // mov ecx, eax ; mov edx, edi
    c.push(0xe8); // call set_screen_size
    c.extend(rel(SET_SCREEN_SIZE, at + c.len() + 4));
    c.extend([0x39, 0xfd, 0x74, (end - (c.len() + 4)) as u8]); // cmp ebp, edi ; je end
    c.extend([0xb1, 0x01, 0xe8]); // mov cl, 1 ; call height_changed
    c.extend(rel(HEIGHT_CHANGED, at + c.len() + 4));
    c.extend([0xeb, (end - (c.len() + 2)) as u8]); // jmp end
    c.resize(end, 0xcc);
    c
}

/// The code for [`POOL_CHECK`]: `jmp +1` over the `int3`.
pub fn pool_check_code() -> Vec<u8> {
    let mut c = POOL_CHECK.bytes[..8].to_vec();
    c[6] = 0xeb;
    c
}

/// What became of a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    Written,
    /// Its bytes are not the ones expected: left alone.
    Differs,
    Failed(&'static str),
}

/// Writes `code` over `site` in the image of `size` bytes at `base`, if its bytes are the
/// expected ones.
///
/// # Safety
/// The image is mapped and no thread runs its code yet.
pub unsafe fn write(base: usize, size: usize, site: &Site, code: &[u8]) -> Done {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if code.len() > site.bytes.len() {
        return Done::Failed("code longer than the bytes compared");
    }
    if site.at.checked_add(site.bytes.len()).is_none_or(|end| end > size) {
        return Done::Failed("outside the image");
    }
    let at = base + site.at;
    // SAFETY: inside the mapped image (checked above).
    let there = unsafe { std::slice::from_raw_parts(at as *const u8, site.bytes.len()) };
    if there != site.bytes {
        return Done::Differs;
    }
    let mut old = 0;
    // SAFETY: inside the image; made writable for this and put back; nothing runs it yet.
    unsafe {
        if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Done::Failed("Windows would not make it writable");
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
        VirtualProtect(at as *const _, code.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
    }
    Done::Written
}

/// Gives the title the output size asked for ([`asked`]).
///
/// # Safety
/// The image of `size` bytes at `base` is mapped and no thread runs its code yet.
pub unsafe fn apply(base: usize, size: usize) {
    let Some((w, h)) = asked() else {
        tracing::info!("the title's own output size (ARCLAB_OUTPUT=title)");
        return;
    };
    let mut places = vec![(&APPLY, apply_code(w, h))];
    if (w, h) != (3840, 2160) {
        places.push((&POOL_CHECK, pool_check_code()));
    }
    for (site, code) in places {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, &code) };
        let at = format_args!("title+{:#x}", site.at).to_string();
        match done {
            Done::Written => tracing::info!(at, what = site.what, width = w, height = h, "the output size"),
            Done::Differs => tracing::warn!(
                at,
                what = site.what,
                "the output size: the title's bytes there are not the ones expected (another build?), left alone"
            ),
            Done::Failed(why) => tracing::warn!(at, what = site.what, why, "the output size: not written"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_sizes_parse() {
        assert_eq!(parse("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse(" 2560X1440 "), Some((2560, 1440)));
        assert_eq!(parse("1600x900"), None, "not one of the title's modes");
        assert_eq!(parse("1080p"), None);
    }

    /// The target of the `rel32` ending at `end` in `bytes`, placed at [`APPLY`].
    fn target(bytes: &[u8], end: usize) -> i64 {
        (APPLY.at + end) as i64 + i64::from(i32::from_le_bytes(bytes[end - 4..end].try_into().unwrap()))
    }

    #[test]
    fn the_titles_block_calls_what_its_notes_say() {
        let b = APPLY.bytes;
        assert_eq!(b.len(), 61);
        assert_eq!(target(b, 6), (SCREEN_HEIGHT - 4) as i64, "the screen width");
        assert_eq!(target(b, 27), SET_SCREEN_SIZE as i64);
        assert_eq!(target(b, 41), SCREEN_HEIGHT as i64);
        assert_eq!(target(b, 50), SET_SCREEN_SIZE as i64);
        assert_eq!(target(b, 61), HEIGHT_CHANGED as i64);
    }

    #[test]
    fn the_new_block_keeps_the_titles_calls_and_ends_where_it_did() {
        let c = apply_code(1920, 1080);
        assert_eq!(c.len(), APPLY.bytes.len());
        assert_eq!(c[1..5], 1920u32.to_le_bytes());
        assert_eq!(c[12..16], 1080u32.to_le_bytes());
        assert_eq!(target(&c, 28), SCREEN_HEIGHT as i64);
        assert_eq!(target(&c, 37), SET_SCREEN_SIZE as i64);
        assert_eq!(target(&c, 48), HEIGHT_CHANGED as i64);
        assert_eq!(41 + c[40] as usize, 61, "je lands at the end");
        assert_eq!(50 + c[49] as usize, 61, "jmp lands at the end");
        assert!(c[50..].iter().all(|&x| x == 0xcc));
        assert_eq!(
            pool_check_code(),
            [0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0xeb, 0x01]
        );
    }
}
