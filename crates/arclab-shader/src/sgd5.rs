//! `SGD5`, the engine's shader file (inside `shaders.rpf`): each record holds one shader
//! container, packed with raw deflate. The file's header tables are not read; records are found
//! by their marker and checked by their sizes. The layout is from the VIctory projects' notes,
//! read anew here:
//!
//! ```text
//! u8 name length (with its NUL), name, NUL, u8 kind,
//! u32 n, u32 0x000DDCE7 (the marker), u32 n, u32 unpacked size, raw deflate (to marker + n)
//! ```
//!
//! For translating every shader of a title ahead of a run (`arclab warm`).

/// The file's magic.
pub const MAGIC: &[u8; 4] = b"SGD5";
const MARKER: [u8; 4] = 0x000D_DCE7_u32.to_le_bytes();
/// Containers are a few MiB at most: larger sizes are not records.
const MAX_UNPACKED: usize = 64 << 20;

/// One record: where its marker is, its name when the bytes before it read as one, its kind
/// (0x32 for most shaders), and its packed container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    pub offset: usize,
    pub name: Option<&'a str>,
    pub kind: u8,
    packed: &'a [u8],
    unpacked_size: usize,
}

impl Record<'_> {
    /// Where the record's bytes end: past its packed container.
    pub fn end(&self) -> usize {
        self.offset + 12 + self.packed.len()
    }

    /// The shader container, or `None` if its stream does not unpack to its size.
    pub fn unpack(&self) -> Option<Vec<u8>> {
        let mut out = vec![0u8; self.unpacked_size];
        let (done, code) =
            zlib_rs::decompress_slice(&mut out, self.packed, zlib_rs::InflateConfig { window_bits: -15 });
        (code == zlib_rs::ReturnCode::Ok && done.len() == self.unpacked_size).then_some(out)
    }
}

/// Whether `file` holds SGD5 data.
pub fn is_sgd5(file: &[u8]) -> bool {
    find(file, MAGIC).is_some()
}

/// Every record in `file`, in file order.
pub fn records(file: &[u8]) -> impl Iterator<Item = Record<'_>> {
    let mut from = 0;
    std::iter::from_fn(move || {
        while let Some(at) = find(&file[from..], &MARKER).map(|i| from + i) {
            from = at + 1;
            if let Some(r) = record(file, at) {
                return Some(r);
            }
        }
        from = file.len();
        None
    })
}

/// Where `needle` (two bytes or more) first starts in `haystack`. Its first two bytes are
/// looked for 16 positions at a time, so that a title's 150 GB of files are searched at the
/// disk's speed.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let last = haystack.len().checked_sub(needle.len())?;
    let is_at = |at: usize| haystack[at..at + needle.len()] == *needle;
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{
            __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
        };
        // SAFETY: SSE2 is part of every x86-64 processor. The loads read 16 bytes from `i` and
        // from `i + 1`, inside `haystack` while `i + 17 <= haystack.len()`.
        unsafe {
            let first = _mm_set1_epi8(needle[0] as i8);
            let second = _mm_set1_epi8(needle[1] as i8);
            while i + 17 <= haystack.len() {
                let p = haystack.as_ptr().add(i);
                let a = _mm_cmpeq_epi8(_mm_loadu_si128(p.cast::<__m128i>()), first);
                let b = _mm_cmpeq_epi8(_mm_loadu_si128(p.add(1).cast::<__m128i>()), second);
                let mut both = _mm_movemask_epi8(_mm_and_si128(a, b)) as u32;
                while both != 0 {
                    let at = i + both.trailing_zeros() as usize;
                    if at <= last && is_at(at) {
                        return Some(at);
                    }
                    both &= both - 1;
                }
                i += 16;
            }
        }
    }
    (i..=last).find(|&at| is_at(at))
}

fn record(file: &[u8], at: usize) -> Option<Record<'_>> {
    let u32_at = |o: usize| {
        file.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let n = u32_at(at.checked_sub(4)?)?;
    let unpacked_size = u32_at(at + 8)?;
    if u32_at(at + 4)? != n || n < 12 || unpacked_size == 0 || unpacked_size > MAX_UNPACKED {
        return None;
    }
    let nul = at.checked_sub(6)?;
    Some(Record {
        offset: at,
        name: (file[nul] == 0).then(|| name_before(file, nul)).flatten(),
        kind: file[at - 5],
        packed: file.get(at + 12..at + n)?,
        unpacked_size,
    })
}

/// The printable name that ends at `nul` and follows its length byte.
fn name_before(file: &[u8], nul: usize) -> Option<&str> {
    let run = file[..nul]
        .iter()
        .rposition(|b| !b.is_ascii_graphic())
        .map_or(0, |p| p + 1);
    // From 32 characters on, the length byte is printable too.
    (run.saturating_sub(1)..nul)
        .find(|&l| usize::from(file[l]) == nul - l)
        .and_then(|l| std::str::from_utf8(&file[l + 1..nul]).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_bytes(name: &str, kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(payload.len())];
        let config = zlib_rs::DeflateConfig {
            window_bits: -15,
            ..zlib_rs::DeflateConfig::new(6)
        };
        let (packed, code) = zlib_rs::compress_slice(&mut buf, payload, config);
        assert_eq!(code, zlib_rs::ReturnCode::Ok);
        let n = (packed.len() + 12) as u32;
        let mut out = vec![0xF4, 0x01, 0, 0, name.len() as u8 + 1];
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&[0, kind]);
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&MARKER);
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(packed);
        out
    }

    #[test]
    fn records_unpack_to_their_containers() {
        let first: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
        let second = b"DXBC and some more bytes of a container".to_vec();
        let mut file = b"SGD5 header".to_vec();
        file.extend(record_bytes("PS_Test_1234_Wrapped", 0x32, &first));
        file.extend(record_bytes("CS_Other", 0x3c, &second));
        assert!(is_sgd5(&file));
        let found: Vec<_> = records(&file).collect();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, Some("PS_Test_1234_Wrapped"));
        assert_eq!((found[0].kind, found[1].kind), (0x32, 0x3c));
        assert_eq!(found[0].unpack().as_deref(), Some(&first[..]));
        assert_eq!(found[1].unpack().as_deref(), Some(&second[..]));
        // The second record's bytes start 11 bytes and its name before its marker.
        assert_eq!(found[0].end(), found[1].offset - 11 - "CS_Other".len());
        assert_eq!(found[1].end(), file.len());
    }

    #[test]
    fn find_agrees_with_a_plain_search() {
        let plain = |h: &[u8], n: &[u8]| h.windows(n.len()).position(|w| w == n);
        let mut bytes: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for needle in [&MARKER[..], &MAGIC[..], &[0xE7, 0xDC][..]] {
            assert_eq!(find(&bytes, needle), plain(&bytes, needle));
            // Planted at every alignment near both ends, and cut short at the end.
            for at in (0..40).chain(bytes.len() - 40..bytes.len()) {
                let mut h = bytes.clone();
                let n = needle.len().min(h.len() - at);
                h[at..at + n].copy_from_slice(&needle[..n]);
                assert_eq!(find(&h, needle), plain(&h, needle), "{needle:x?} at {at}");
                assert_eq!(find(&h[..at], needle), plain(&h[..at], needle));
            }
        }
        // A first byte that repeats everywhere, and bytes shorter than the needle.
        bytes.fill(0xE7);
        assert_eq!(find(&bytes, &MARKER), None);
        assert_eq!(find(&MARKER[..3], &MARKER), None);
        assert_eq!(find(&[], &MARKER), None);
    }

    /// The containers of a title's SGD5 file with no vertex, pixel, compute or mesh program
    /// (the translator refuses them), by their programs' stages, with a few names each:
    /// `ARCLAB_SGD5=<file> cargo test -p arclab-shader --lib other_stages -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads a title's own file"]
    fn other_stages() {
        use crate::native::HwStage;
        let Ok(path) = std::env::var("ARCLAB_SGD5") else {
            return;
        };
        let data = std::fs::read(path).unwrap();
        let mut by: std::collections::BTreeMap<String, (usize, Vec<String>)> = Default::default();
        for r in records(&data) {
            let Some(bytes) = r.unpack() else { continue };
            let Ok(c) = crate::Container::parse(&bytes) else {
                continue;
            };
            let Some(part) = c.part(crate::FourCC::DXIL).or(c.part(crate::FourCC::ACCC)) else {
                continue;
            };
            let Ok(programs) = crate::native_programs(part.data) else {
                continue;
            };
            let stages: Vec<HwStage> = programs.iter().map(|p| p.stage).collect();
            if stages
                .iter()
                .any(|s| matches!(s, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
            {
                continue;
            }
            let e = by.entry(format!("{stages:?}")).or_default();
            e.0 += 1;
            if e.1.len() < 6 {
                e.1.push(r.name.unwrap_or("?").to_string());
            }
        }
        for (stages, (n, names)) in by {
            println!("{n:>5} {stages}: {}", names.join(", "));
        }
    }

    #[test]
    fn damaged_records_are_left_out_or_do_not_unpack() {
        let payload = vec![9u8; 3000];
        let whole = record_bytes("VS_Cut", 0x32, &payload);
        // Cut short: no record (its packed bytes run past the end).
        assert_eq!(records(&whole[..whole.len() - 10]).count(), 0);
        // A changed byte in the stream: found, but it does not unpack to its size.
        let mut changed = whole.clone();
        let last = changed.len() - 3;
        changed[last] ^= 0xff;
        assert!(records(&changed).all(|r| r.unpack().as_deref() != Some(&payload[..])));
        // Markers with sizes that do not agree, and bytes that are nothing.
        let mut odd = vec![0u8; 64];
        odd[20..24].copy_from_slice(&MARKER);
        assert_eq!(records(&odd).count(), 0);
        assert_eq!(records(&[]).count(), 0);
        assert!(!is_sgd5(b"nothing here"));
    }
}
