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

/// The translator's version and settings, which decide what a shader becomes ([`settle`]).
static SETTINGS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
/// The file in the cache's root that keeps the last run's heap sizes, for `warm`.
const LAST: &str = "last-settings.txt";
/// The title's own heap sizes (measured: 1,245,184 view records, 128 sampler records), for a
/// `warm` before any run has written its own.
const TITLE_HEAPS: (u32, u32) = (1_245_184, 128);

/// `%LOCALAPPDATA%\ArcLab\cache\shaders`.
fn cache_root() -> Option<std::path::PathBuf> {
    Some(
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("ArcLab")
            .join("cache")
            .join("shaders"),
    )
}

/// The cache's folder for the translator's version and settings: a new folder when either
/// changes, so a translation is never read back for other settings.
fn cache_dir() -> Option<&'static std::path::Path> {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = cache_root()?.join(SETTINGS.get()?);
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    })
    .as_deref()
}

/// A name for a container that stays the same from one build to the next: its length and
/// FNV-1a.
fn file_name(code: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in code {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}{h:016x}", code.len())
}

/// A translation from the cache: `.ahs` a translation, `.no` why there is none.
fn from_cache(name: &str) -> Option<Translated> {
    let dir = cache_dir()?;
    if let Ok(bytes) = std::fs::read(dir.join(format!("{name}.ahs"))) {
        return HostShader::from_bytes(&bytes).map(|s| Ok(Arc::new(s)));
    }
    let why = std::fs::read_to_string(dir.join(format!("{name}.no"))).ok()?;
    Some(Err(Arc::from(why)))
}

/// Keeps a translation in the cache (written whole, then named).
fn to_cache(name: &str, t: &Translated) {
    let Some(dir) = cache_dir() else { return };
    let (file, bytes) = match t {
        Ok(s) => (format!("{name}.ahs"), s.to_bytes()),
        Err(why) => (format!("{name}.no"), why.as_bytes().to_vec()),
    };
    let part = dir.join(format!("{file}.{}.part", std::process::id()));
    if std::fs::write(&part, bytes).is_ok() && std::fs::rename(&part, dir.join(&file)).is_err() {
        let _ = std::fs::remove_file(&part);
    }
}

/// The translator on one container, a panic of its taken as a refusal.
fn translate_now(code: &[u8]) -> Translated {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arclab_shader::emit::translate(code)
    })) {
        Ok(Ok(s)) => Ok(Arc::new(s)),
        Ok(Err(e)) => Err(Arc::from(e.to_string())),
        Err(_) => Err(Arc::from("the translator stopped on this shader")),
    }
}

/// What [`warm`] has done so far.
#[derive(Debug, Clone, Default)]
pub struct WarmProgress {
    /// Shader records found in the files read so far, and the files.
    pub found: usize,
    pub files: usize,
    /// Of those: in the cache already, translated now, refused by the translator.
    pub cached: usize,
    pub translated: usize,
    pub refused: usize,
    /// The file being read.
    pub file: String,
}

/// Translates every shader of the title's SGD5 files (`.rpf` files up to 2 GiB under `game`)
/// into the cache, on `threads` threads, telling `report` how far it is about twice a second.
/// The settings are the last run's (`last-settings.txt`), else the title's measured ones; the
/// card is opened for its wave size.
pub fn warm(game: &std::path::Path, threads: usize, report: &(dyn Fn(&WarmProgress) + Sync)) -> WarmProgress {
    use std::sync::atomic::AtomicUsize;
    let (views, samplers) = cache_root()
        .and_then(|r| std::fs::read_to_string(r.join(LAST)).ok())
        .and_then(|t| {
            let mut w = t.split_whitespace().map(str::parse::<u32>);
            Some((w.next()?.ok()?, w.next()?.ok()?))
        })
        .unwrap_or(TITLE_HEAPS);
    crate::descriptor::LARGEST[0].store(views, Ordering::Relaxed);
    crate::descriptor::LARGEST[1].store(samplers, Ordering::Relaxed);
    settle();
    let mut files = Vec::new();
    let mut stack = vec![game.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.metadata() {
                Ok(m) if m.is_dir() => stack.push(path),
                Ok(m)
                    if m.len() <= 2 << 30
                        && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rpf")) =>
                {
                    files.push(path);
                }
                _ => {}
            }
        }
    }
    files.sort();
    let seen = Mutex::new(std::collections::HashSet::new());
    let counts = [const { AtomicUsize::new(0) }; 4]; // found, cached, translated, refused
    let mut progress = WarmProgress::default();
    for path in files {
        progress.files += 1;
        progress.file = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let Ok(data) = std::fs::read(&path) else { continue };
        if !arclab_shader::sgd5::is_sgd5(&data) {
            continue;
        }
        let records: Vec<_> = arclab_shader::sgd5::records(&data).collect();
        counts[0].fetch_add(records.len(), Ordering::Relaxed);
        let next = AtomicUsize::new(0);
        let left = AtomicUsize::new(records.len());
        std::thread::scope(|s| {
            for _ in 0..threads.max(1) {
                s.spawn(|| {
                    while let Some(r) = records.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let outcome = r.unpack().map(|code| {
                            let name = file_name(&code);
                            if !seen
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(name.clone())
                                || from_cache(&name).is_some()
                            {
                                return 1;
                            }
                            let t = translate_now(&code);
                            to_cache(&name, &t);
                            if t.is_ok() { 2 } else { 3 }
                        });
                        counts[outcome.unwrap_or(3)].fetch_add(1, Ordering::Relaxed);
                        left.fetch_sub(1, Ordering::Relaxed);
                    }
                });
            }
            loop {
                let snapshot = WarmProgress {
                    found: counts[0].load(Ordering::Relaxed),
                    cached: counts[1].load(Ordering::Relaxed),
                    translated: counts[2].load(Ordering::Relaxed),
                    refused: counts[3].load(Ordering::Relaxed),
                    ..progress.clone()
                };
                report(&snapshot);
                if left.load(Ordering::Relaxed) == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
    }
    progress.found = counts[0].load(Ordering::Relaxed);
    progress.cached = counts[1].load(Ordering::Relaxed);
    progress.translated = counts[2].load(Ordering::Relaxed);
    progress.refused = counts[3].load(Ordering::Relaxed);
    progress.file.clear();
    progress
}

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
        let _ = SETTINGS.set(format!(
            "v{}-w{lanes}-r{}-{}-{}-{}-t{}",
            arclab_shader::TRANSLATOR_VERSION,
            records.views,
            records.samplers,
            records.host_views,
            records.host_samplers,
            crate::mirror::TWINS
        ));
        // For `warm`: the title's own heap sizes, as this run found them.
        if let Some(root) = cache_root() {
            let _ = std::fs::create_dir_all(&root);
            let _ = std::fs::write(root.join(LAST), format!("{} {}", records.views, records.samplers));
        }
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
    // Translated ahead of the run (`arclab warm`) or by an earlier one: read back.
    let name = file_name(code);
    if let Some(t) = from_cache(&name) {
        static FROM_CACHE: AtomicU64 = AtomicU64::new(0);
        let n = FROM_CACHE.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 4 || n.is_power_of_two() {
            tracing::info!(n, "shaders read from the cache");
        }
        DONE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, t.clone());
        return t;
    }
    let started = Instant::now();
    // A translator panic is a shader it cannot take, not a reason to stop the title.
    let t = translate_now(code);
    to_cache(&name, &t);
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
