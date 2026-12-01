//! A translated shader as bytes, for a cache on disk: shaders translated ahead of a run
//! (`arclab warm`) or by an earlier run are read back instead of translated again.
//!
//! The layout is ArcLab's own, little-endian: the magic, then each field of [`HostShader`] in
//! order, every list as a `u32` count and its items. A file that does not read whole, or that
//! has bytes left over, is no shader ([`HostShader::from_bytes`] answers `None`).

use super::{HostShader, StaticSampler, UserData};
use crate::native::{HwStage, RootType};
use crate::resource::RootIndexedView;

const MAGIC: &[u8; 4] = b"AHS1";

struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn count(&mut self, n: usize) {
        self.u32(u32::try_from(n).unwrap_or(u32::MAX));
    }
}

struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    /// A count no larger than what is left could hold, at `size` bytes an item.
    fn count(&mut self, size: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        (n.checked_mul(size)? <= self.0.len()).then_some(n)
    }
}

const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(root: RootType) -> (u8, u32) {
    match root {
        RootType::Constants => (0, 0),
        RootType::Descriptor => (1, 0),
        RootType::Table => (2, 0),
        RootType::ImmediateSampler => (3, 0),
        RootType::ResourceHeap => (4, 0),
        RootType::SamplerHeap => (5, 0),
        RootType::Other(v) => (6, v),
    }
}

fn root_of(code: u8, other: u32) -> Option<RootType> {
    Some(match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        6 => RootType::Other(other),
        _ => return None,
    })
}

impl HostShader {
    /// The translation as bytes ([`HostShader::from_bytes`] reads them back).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut o = Out(Vec::with_capacity(self.dxil.len() + 256));
        o.0.extend_from_slice(MAGIC);
        o.u8(STAGES.iter().position(|&s| s == self.stage).unwrap_or(0) as u8);
        o.count(self.dxil.len());
        o.0.extend_from_slice(&self.dxil);
        o.count(self.user_data.len());
        for u in &self.user_data {
            let (code, other) = root_code(u.root);
            o.u32(u.index);
            o.u8(u.slot);
            o.u8(code);
            o.u32(other);
            o.u32(u.dword);
        }
        o.count(self.samplers.len());
        for s in &self.samplers {
            s.iter().for_each(|&w| o.u32(w));
        }
        o.count(self.static_samplers.len());
        for s in &self.static_samplers {
            o.u32(s.filter);
            s.address.iter().for_each(|&a| o.u32(a));
            o.f32(s.mip_lod_bias);
            o.u32(s.max_anisotropy);
            o.u32(s.comparison);
            o.u32(s.border);
            o.f32(s.min_lod);
            o.f32(s.max_lod);
        }
        for list in [&self.root_cbvs, &self.root_srvs, &self.root_uavs] {
            o.count(list.len());
            o.0.extend_from_slice(list);
        }
        o.count(self.root_indexed_views.len());
        for v in &self.root_indexed_views {
            o.u8(v.table_slot);
            o.u8(v.constant_slot);
            o.u32(v.constant_dword);
            o.u32(v.byte_offset);
            o.u8(v.shift);
        }
        o.0
    }

    /// The translation [`HostShader::to_bytes`] wrote; `None` for bytes that are not one.
    pub fn from_bytes(bytes: &[u8]) -> Option<HostShader> {
        let mut i = In(bytes);
        if i.take(4)? != MAGIC {
            return None;
        }
        let stage = *STAGES.get(usize::from(i.u8()?))?;
        let n = i.count(1)?;
        let dxil = i.take(n)?.to_vec();
        let n = i.count(14)?;
        let mut user_data = Vec::with_capacity(n);
        for _ in 0..n {
            let index = i.u32()?;
            let slot = i.u8()?;
            let code = i.u8()?;
            let other = i.u32()?;
            user_data.push(UserData {
                index,
                slot,
                root: root_of(code, other)?,
                dword: i.u32()?,
            });
        }
        let n = i.count(16)?;
        let mut samplers = Vec::with_capacity(n);
        for _ in 0..n {
            samplers.push([i.u32()?, i.u32()?, i.u32()?, i.u32()?]);
        }
        let n = i.count(40)?;
        let mut static_samplers = Vec::with_capacity(n);
        for _ in 0..n {
            static_samplers.push(StaticSampler {
                filter: i.u32()?,
                address: [i.u32()?, i.u32()?, i.u32()?],
                mip_lod_bias: i.f32()?,
                max_anisotropy: i.u32()?,
                comparison: i.u32()?,
                border: i.u32()?,
                min_lod: i.f32()?,
                max_lod: i.f32()?,
            });
        }
        let mut lists: [Vec<u8>; 3] = Default::default();
        for list in &mut lists {
            let n = i.count(1)?;
            *list = i.take(n)?.to_vec();
        }
        let [root_cbvs, root_srvs, root_uavs] = lists;
        let n = i.count(11)?;
        let mut root_indexed_views = Vec::with_capacity(n);
        for _ in 0..n {
            root_indexed_views.push(RootIndexedView {
                table_slot: i.u8()?,
                constant_slot: i.u8()?,
                constant_dword: i.u32()?,
                byte_offset: i.u32()?,
                shift: i.u8()?,
            });
        }
        i.0.is_empty().then_some(HostShader {
            stage,
            dxil,
            user_data,
            samplers,
            static_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            root_indexed_views,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: (0..300u32).map(|i| i as u8).collect(),
            user_data: vec![
                UserData {
                    index: 3,
                    slot: 1,
                    root: RootType::Table,
                    dword: 2,
                },
                UserData {
                    index: 7,
                    slot: 4,
                    root: RootType::Other(9),
                    dword: 0,
                },
            ],
            samplers: vec![[1, 2, 3, 4]],
            static_samplers: vec![StaticSampler {
                filter: 0x15,
                address: [1, 3, 4],
                mip_lod_bias: -0.5,
                max_anisotropy: 16,
                comparison: 4,
                border: 1,
                min_lod: 0.0,
                max_lod: 13.0,
            }],
            root_cbvs: vec![2, 5],
            root_srvs: vec![],
            root_uavs: vec![7],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 3,
                constant_slot: 1,
                constant_dword: 2,
                byte_offset: 64,
                shift: 5,
            }],
        }
    }

    #[test]
    fn a_translation_reads_back_as_it_was() {
        let s = sample();
        assert_eq!(HostShader::from_bytes(&s.to_bytes()), Some(s));
    }

    #[test]
    fn damaged_bytes_are_no_translation() {
        let bytes = sample().to_bytes();
        for cut in 0..bytes.len() {
            assert_eq!(HostShader::from_bytes(&bytes[..cut]), None, "cut at {cut}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(HostShader::from_bytes(&longer), None, "bytes left over");
        let mut stage = bytes.clone();
        stage[4] = 200;
        assert_eq!(HostShader::from_bytes(&stage), None, "no such stage");
        let mut count = bytes;
        count[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(HostShader::from_bytes(&count), None, "a count past the end");
    }
}
