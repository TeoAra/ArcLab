//! Base relocations, applied to an image as it lies in memory.

use arclab_image::{Image, dir};

use crate::LoadError;

/// `IMAGE_REL_BASED_ABSOLUTE`: padding.
const ABSOLUTE: u16 = 0;
/// `IMAGE_REL_BASED_HIGHLOW`: a 32-bit address.
const HIGHLOW: u16 = 3;
/// `IMAGE_REL_BASED_DIR64`: a 64-bit address.
const DIR64: u16 = 10;

/// Adds `delta` to every address the image's relocation table names in `mapped` (the
/// image as mapped: byte 0 is RVA 0). Returns how many addresses were changed.
pub fn apply(image: &Image, mapped: &mut [u8], delta: u64) -> Result<u32, LoadError> {
    let Some(d) = image.directory(dir::BASE_RELOCATION) else {
        return Ok(0);
    };
    let table = image.bytes_at(d.rva, d.size as usize, "the relocation table")?;
    apply_table(table, mapped, delta)
}

/// [`apply`] over the raw table: blocks of a page RVA, a block size, and 16-bit entries
/// (kind in the top four bits, offset in the page in the low twelve).
pub fn apply_table(table: &[u8], mapped: &mut [u8], delta: u64) -> Result<u32, LoadError> {
    let mut at = 0usize;
    let mut applied = 0;
    while at + 8 <= table.len() {
        let page = u32::from_le_bytes([table[at], table[at + 1], table[at + 2], table[at + 3]]);
        let size = u32::from_le_bytes([table[at + 4], table[at + 5], table[at + 6], table[at + 7]]) as usize;
        if size < 8 || at + size > table.len() {
            return Err(LoadError::Relocation {
                rva: page,
                kind: u16::MAX,
            });
        }
        for pair in table[at + 8..at + size].as_chunks::<2>().0 {
            let entry = u16::from_le_bytes(*pair);
            let kind = entry >> 12;
            let rva = page.wrapping_add(u32::from(entry & 0xfff));
            let at_rva = rva as usize;
            match kind {
                ABSOLUTE => {}
                DIR64 => {
                    let slot = mapped
                        .get_mut(at_rva..at_rva + 8)
                        .ok_or(LoadError::Relocation { rva, kind })?;
                    let mut word = [0u8; 8];
                    word.copy_from_slice(slot);
                    slot.copy_from_slice(&u64::from_le_bytes(word).wrapping_add(delta).to_le_bytes());
                    applied += 1;
                }
                HIGHLOW => {
                    let slot = mapped
                        .get_mut(at_rva..at_rva + 4)
                        .ok_or(LoadError::Relocation { rva, kind })?;
                    let mut word = [0u8; 4];
                    word.copy_from_slice(slot);
                    let value = u32::from_le_bytes(word).wrapping_add(delta as u32);
                    slot.copy_from_slice(&value.to_le_bytes());
                    applied += 1;
                }
                _ => return Err(LoadError::Relocation { rva, kind }),
            }
        }
        at += size;
    }
    Ok(applied)
}
