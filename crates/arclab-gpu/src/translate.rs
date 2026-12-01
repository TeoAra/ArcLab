//! The title's shaders for the B580: each shader container translated once, by its bytes,
//! with `arclab-shader` (the console GPU's code to DXIL, ported from the VIctory projects).
//!
//! The title makes tens of thousands of pipelines and draws with a few dozen of them at a time
//! (the VIctory projects measured some 60,000 in the first 20 seconds), and many pipelines
//! share shaders, so a shader is translated when a pipeline that has it is first used, and
//! kept by its bytes.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::Instant;

use arclab_shader::emit::HostShader;

use crate::adapter;

/// A translation, or why there is none.
pub type Translated = Result<Arc<HostShader>, Arc<str>>;

static DONE: LazyLock<Mutex<HashMap<(usize, u64), Translated>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Shaders translated, refused, and the microseconds spent.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Tells the translator what the card runs and how ArcLab binds: the card's widest wave (32
/// lanes on the B580), so that console programs written for 64-lane waves get their 32-lane
/// forms; descriptors through the title's records into the B580's heaps (`mirror.rs`), with
/// raw twins; constant buffers read as raw bytes, which need no 256-byte alignment.
fn settle() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use arclab_shader::emit::{Records, set_constants_raw, set_raw_views, set_records};
        let lanes = adapter::host().map_or(32, |h| h.caps.wave_lanes.1);
        arclab_shader::emit::set_host_max_wave(lanes);
        let largest = |k: usize, default: u32| match crate::descriptor::LARGEST[k].load(Ordering::Relaxed) {
            0 => default,
            n => n,
        };
        let records = Records {
            views: largest(0, 1 << 21),
            samplers: largest(1, crate::mirror::SAMPLER_SLOTS),
            host_views: crate::mirror::LAST_VIEW,
            host_samplers: crate::mirror::LAST_SAMPLER,
        };
        set_records(Some(records));
        set_raw_views(crate::mirror::TWINS);
        set_constants_raw(true);
        tracing::info!(
            lanes,
            ?records,
            twins = crate::mirror::TWINS,
            "how shaders are translated for the B580"
        );
    });
}

fn key(code: &[u8]) -> (usize, u64) {
    let mut h = DefaultHasher::new();
    code.hash(&mut h);
    (code.len(), h.finish())
}

/// The translation of the shader container `code`, made on first use.
pub fn shader(code: &[u8]) -> Translated {
    settle();
    let key = key(code);
    if let Some(t) = DONE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return t.clone();
    }
    let started = Instant::now();
    // A translator panic is a shader it cannot take, not a reason to stop the title.
    let t = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arclab_shader::emit::translate(code)
    })) {
        Ok(Ok(s)) => Ok(Arc::new(s)),
        Ok(Err(e)) => Err(Arc::from(e.to_string())),
        Err(_) => Err(Arc::from("the translator stopped on this shader")),
    };
    let took = started.elapsed().as_micros() as u64;
    COUNTS[usize::from(t.is_err())].fetch_add(1, Ordering::Relaxed);
    COUNTS[2].fetch_add(took, Ordering::Relaxed);
    let n = COUNTS[0].load(Ordering::Relaxed) + COUNTS[1].load(Ordering::Relaxed);
    match &t {
        Ok(s) if n <= 8 || n.is_power_of_two() => tracing::info!(
            n,
            stage = ?s.stage,
            dxil_bytes = s.dxil.len(),
            user_data = s.user_data_dwords(),
            micros = took,
            "a shader translated"
        ),
        Err(e) => tracing::warn!(n, bytes = code.len(), error = %e, "a shader the translator refused"),
        _ => {}
    }
    DONE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, t.clone());
    t
}

/// Shaders translated and refused so far, and the milliseconds spent translating.
pub fn counts() -> (u64, u64, u64) {
    (
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed) / 1000,
    )
}
