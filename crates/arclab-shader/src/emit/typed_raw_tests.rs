// Ported from the VIctory projects: victory-shader/src/emit/typed_raw_tests.rs (GPL-3.0-or-later). See CREDITS.md.
//! Raw accesses through a typed buffer view on a host without raw twins
//! ([`super::shader::typed_raw`]): the title's light grid is a typed R32_UINT
//! view that the light proxies write with `buffer_atomic_or` by index, which
//! the translation makes raw. Run on the host GPU and WARP.

use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, SLOT_STRIDES_BYTES, SLOT_WORDS, VIEW_INTEGER, VIEW_TYPED, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

/// Elements of the typed view: a quarter of its bytes is its first 4 elements.
const ELEMENTS: u32 = 16;

/// One wave32 thread, the table at s0 (its first entry a UAV of 4-byte
/// elements, as the light grid's), lowered with [`super::shader::typed_raw`]
/// on or off on a host without raw twins.
fn build(words: &[u32], typed_raw: bool) -> Result<HostShader, ShaderError> {
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    super::shader::RAW_VIEWS_HERE.set(Some(0));
    super::shader::TYPED_RAW_HERE.set(Some(typed_raw));
    let lowered = (|| {
        let p = ir::build(&native.code, native.wave64, native.vgprs)?;
        let st = structure::structure(&p)?;
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
        let io = io::raise(&p, &native)?;
        lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
    })();
    super::shader::TYPED_RAW_HERE.set(None);
    super::shader::RAW_VIEWS_HERE.set(None);
    let lowered = lowered?;
    let shader = HostShader {
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: Vec::new(),
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        v.validate(&mut shader.dxil.clone())
            .expect("DXIL validation failed");
    } else {
        eprintln!("no dxil.dll; validation skipped");
    }
    Ok(shader)
}

/// The descriptor at the table's first entry in s[20:23]; then, through it:
/// `buffer_atomic_or` of 0x11 at element 13, `buffer_store_dword` of 0x22 at
/// byte 40 (element 10) and of 0x33 at byte 0, a `buffer_load_dword` of
/// element 13 and its store at byte 60 (element 15); all ones at element 11
/// and a NaN with a payload at element 12, which is loaded and stored again
/// at element 14 (the typed accesses go through a float typed view: its bits
/// must pass). All but the store at byte 0 lie past the view's first quarter.
const PROGRAM: &[u32] = &[
    0xBE82_0300, // s_mov_b32 s2, s0
    0xBE83_0380, // s_mov_b32 s3, 0
    0xF408_0501, // s_load_dwordx4 s[20:23], s[2:3], 0
    0xFA00_0000,
    0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
    0x7E02_02FF, // v_mov_b32 v1, 0x11
    0x0000_0011,
    0x7E04_028D, // v_mov_b32 v2, 13
    0xE0E8_2000, // buffer_atomic_or v1, v2, s[20:23], 0 idxen
    0x8005_0102,
    0x7E06_02FF, // v_mov_b32 v3, 0x22
    0x0000_0022,
    0x7E08_02A8, // v_mov_b32 v4, 40
    0xE070_1000, // buffer_store_dword v3, v4, s[20:23], 0 offen
    0x8005_0304,
    0x7E0A_02FF, // v_mov_b32 v5, 0x33
    0x0000_0033,
    0x7E0C_0280, // v_mov_b32 v6, 0
    0xE070_1000, // buffer_store_dword v5, v6, s[20:23], 0 offen
    0x8005_0506,
    0xE030_2000, // buffer_load_dword v8, v2, s[20:23], 0 idxen
    0x8005_0802,
    0xBF8C_3F70, // s_waitcnt vmcnt(0)
    0x7E12_02BC, // v_mov_b32 v9, 60
    0xE070_1000, // buffer_store_dword v8, v9, s[20:23], 0 offen
    0x8005_0809,
    0x7E14_02C1, // v_mov_b32 v10, -1
    0x7E16_02AC, // v_mov_b32 v11, 44
    0xE070_1000, // buffer_store_dword v10, v11, s[20:23], 0 offen
    0x8005_0A0B,
    0x7E18_02FF, // v_mov_b32 v12, 0x7fc00001
    0x7FC0_0001,
    0x7E1A_02B0, // v_mov_b32 v13, 48
    0xE070_1000, // buffer_store_dword v12, v13, s[20:23], 0 offen
    0x8005_0C0D,
    0xE030_1000, // buffer_load_dword v14, v13, s[20:23], 0 offen
    0x8005_0E0D,
    0xBF8C_3F70, // s_waitcnt vmcnt(0)
    0x7E1E_02B8, // v_mov_b32 v15, 56
    0xE070_1000, // buffer_store_dword v14, v15, s[20:23], 0 offen
    0x8005_0E0F,
    0xBF81_0000, // s_endpgm
];

/// What the view holds after [`PROGRAM`], per device; `words`: the host's
/// table of words (with [`SLOT_WORDS`]), none when the shader reads none.
fn run(shader: &HostShader, words: Option<Vec<u32>>) -> Vec<(&'static str, Vec<u32>)> {
    let mut out = Vec::new();
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            eprintln!("no SM 6.6 {label} device; skipped");
            continue;
        };
        let (root, pso) = host
            .compute_pipeline(shader)
            .unwrap_or_else(|e| panic!("{label}: compute_pipeline failed: {e}"));
        // The table starts at heap index 0.
        let mut roots = vec![(
            0,
            Root::Constants(vec![0; shader.user_data_dwords().max(1) as usize]),
        )];
        if let Some(words) = &words {
            roots.push((
                1,
                Root::View {
                    srv: true,
                    data: words.clone(),
                },
            ));
        }
        let views = [View::UintUav(ELEMENTS)];
        let got = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots,
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        out.push((label, got[0].clone()));
    }
    out
}

/// What [`PROGRAM`] leaves where the console's descriptor bounds the
/// elements, not the bytes.
fn expected() -> Vec<u32> {
    let mut want = vec![0u32; ELEMENTS as usize];
    want[0] = 0x33;
    want[10] = 0x22;
    want[11] = 0xFFFF_FFFF;
    want[12] = 0x7FC0_0001;
    want[13] = 0x11;
    want[14] = 0x7FC0_0001;
    want[15] = 0x11;
    want
}

/// With the switch, the shader asks the slot's word and, the view being
/// typed, makes each access a typed one of its element: every element is
/// reached, the last quarter as the first.
#[test]
fn raw_accesses_through_a_typed_view_reach_every_element() {
    let shader = build(PROGRAM, true).expect("translates");
    assert!(shader.root_srvs.contains(&SLOT_WORDS), "{:?}", shader.root_srvs);
    let mut words = vec![0u32; SLOT_STRIDES_BYTES as usize / 4];
    // Slot 0: a typed view of 4-byte unsigned elements.
    words[0] = 4 | VIEW_TYPED | VIEW_INTEGER;
    let results = run(&shader, Some(words));
    assert!(!results.is_empty(), "no SM 6.6 device available");
    for (label, got) in results {
        assert_eq!(got, expected(), "{label}");
    }
}

/// With the switch, a slot whose word says it is no typed view (a raw view on
/// the host, as the title's raw and structured ones are made) keeps the raw
/// accesses: through a raw view of the same 16 dwords the program reaches
/// them all as well.
#[test]
fn raw_accesses_stay_raw_through_a_raw_view() {
    let shader = build(PROGRAM, true).expect("translates");
    let words = vec![0u32; SLOT_STRIDES_BYTES as usize / 4];
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut ran = 0;
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            eprintln!("no SM 6.6 {label} device; skipped");
            continue;
        };
        let (root, pso) = host
            .compute_pipeline(&shader)
            .unwrap_or_else(|e| panic!("{label}: compute_pipeline failed: {e}"));
        let roots = vec![
            (
                0,
                Root::Constants(vec![0; shader.user_data_dwords().max(1) as usize]),
            ),
            (
                1,
                Root::View {
                    srv: true,
                    data: words.clone(),
                },
            ),
        ];
        let views = [View::RawUav(ELEMENTS)];
        let got = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots,
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        assert_eq!(got[0], expected(), "{label}");
        ran += 1;
    }
    assert!(ran > 0, "no SM 6.6 device available");
}

/// The same program on a buffer in the PC's memory, where the layer keeps
/// its host copies of title memory that shaders write: what each device
/// makes of each access (printed): typed (the switch on, the slot's word
/// saying typed) and raw through a typed view (the switch off), and raw
/// through a raw view.
#[test]
fn accesses_to_a_buffer_in_the_pcs_memory() {
    let typed = build(PROGRAM, true).expect("translates");
    let raw = build(PROGRAM, false).expect("translates");
    let mut typed_words = vec![0u32; SLOT_STRIDES_BYTES as usize / 4];
    typed_words[0] = 4 | VIEW_TYPED | VIEW_INTEGER;
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            eprintln!("no SM 6.6 {label} device; skipped");
            continue;
        };
        for (what, shader, words, view_raw) in [
            (
                "typed accesses, typed view",
                &typed,
                Some(typed_words.clone()),
                false,
            ),
            ("raw accesses, typed view", &raw, None, false),
            ("raw accesses, raw view", &raw, None, true),
        ] {
            let (root, pso) = host
                .compute_pipeline(shader)
                .unwrap_or_else(|e| panic!("{label}: compute_pipeline failed: {e}"));
            let mut roots = vec![(
                0,
                Root::Constants(vec![0; shader.user_data_dwords().max(1) as usize]),
            )];
            if let Some(words) = &words {
                roots.push((
                    1,
                    Root::View {
                        srv: true,
                        data: words.clone(),
                    },
                ));
            }
            let views = [View::SystemUav {
                elements: ELEMENTS,
                raw: view_raw,
            }];
            match host.dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots,
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            ) {
                Ok(got) => eprintln!("{label}, {what}: {:x?}", got[0]),
                Err(e) => eprintln!("{label}, {what}: dispatch failed: {e}"),
            }
        }
    }
    eprintln!("console: {:x?}", expected());
}

/// Without the switch: what the host does with raw accesses through a typed
/// view, which D3D12 leaves undefined (printed, not asserted). Intel Arc
/// bounds them by the element count taken as bytes: only element 0 is
/// written.
#[test]
fn raw_accesses_through_a_typed_view_without_the_switch() {
    let shader = build(PROGRAM, false).expect("translates");
    assert!(!shader.root_srvs.contains(&SLOT_WORDS), "{:?}", shader.root_srvs);
    for (label, got) in run(&shader, None) {
        eprintln!("{label}: {got:x?} (console: {:x?})", expected());
    }
}
