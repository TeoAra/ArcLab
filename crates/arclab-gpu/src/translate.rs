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
pub(crate) fn file_name(code: &[u8]) -> String {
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

/// Whether the cache has a translation of the container `name`, or why it has none.
/// `Some(true)` for a translation, `Some(false)` for a refusal, `None` for neither.
fn in_cache(name: &str) -> Option<bool> {
    let dir = cache_dir()?;
    if dir.join(format!("{name}.ahs")).exists() {
        return Some(true);
    }
    dir.join(format!("{name}.no")).exists().then_some(false)
}

/// What [`warm`] has done so far.
#[derive(Debug, Clone, Default)]
pub struct WarmProgress {
    /// Shaders (containers, each counted once) found in the files read so far, and the files.
    pub found: usize,
    pub files: usize,
    /// Of those: translated in the cache already, translated now, refused by the translator
    /// (now or before).
    pub cached: usize,
    pub translated: usize,
    pub refused: usize,
    /// The file being read, how far into it, and its size (bytes).
    pub file: String,
    pub at: u64,
    pub size: u64,
    /// The files read so far that hold shaders, with how many; `None` for a file that could
    /// not be read whole.
    pub by_file: Vec<(String, Option<usize>)>,
}

/// Bytes of a title's file read at once, and how many of them the next read keeps: more than
/// a record can span (its container is 64 MiB at most) with the bytes before its marker, so
/// that every record is whole in one read.
const WINDOW: usize = 512 << 20;
const KEPT: usize = 80 << 20;
/// More than the bytes before a record's marker (its name, kind and size).
const BEFORE: usize = 4 << 10;
/// Shaders closer to each other than this are read as one piece.
const GAP: u64 = 1 << 20;
/// In the cache's root, for every version of the translator: where each of the title's files
/// holds shaders, so that a file is searched whole only once.
const PLACES: &str = "sgd5-places.txt";
/// In the cache's folder: the files whose shaders are all in it, with how many they hold and
/// how many of those the translator refuses.
const WARMED: &str = "warmed.txt";

/// A file of the title's as the lists above name it: its size, when it last changed (seconds
/// since 1970) and its path under the title's folder, separated by tabs.
fn identity(game: &std::path::Path, path: &std::path::Path, meta: &std::fs::Metadata) -> String {
    let changed = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let under = path.strip_prefix(game).unwrap_or(path);
    format!("{}\t{changed}\t{}", meta.len(), under.display())
}

/// A list kept beside the cache: a line per file, its identity, a tab, and a value.
fn read_list(path: Option<&std::path::Path>) -> HashMap<String, String> {
    let text = path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    text.lines()
        .filter_map(|l| l.rsplit_once('\t'))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn add_to_list(path: Option<&std::path::Path>, key: &str, value: &str) {
    use std::io::Write as _;
    let file = path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    if let Some(mut f) = file {
        let _ = writeln!(f, "{key}\t{value}");
    }
}

/// Byte ranges as a place list writes them: `start-end,start-end`, nothing for none.
fn read_places(text: &str) -> Vec<(u64, u64)> {
    text.split(',')
        .filter_map(|r| r.split_once('-'))
        .filter_map(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .collect()
}

/// The shaders' spans joined where they are closer than [`GAP`], written for a place list.
fn write_places(mut spans: Vec<(u64, u64)>) -> String {
    spans.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::new();
    for (start, end) in spans {
        match joined.last_mut() {
            Some(last) if start <= last.1 + GAP => last.1 = last.1.max(end),
            _ => joined.push((start, end)),
        }
    }
    let pieces: Vec<String> = joined.iter().map(|(a, b)| format!("{a}-{b}")).collect();
    pieces.join(",")
}

/// Reads the pieces of the file at `path`, `window` bytes at a time, each read keeping the last
/// `kept` bytes of the one before, and gives `each` every read with the offsets of the records
/// it owns there: each record is owned by exactly one read, which holds it whole (records span
/// less than `kept` minus [`BEFORE`]). The spans `each` returns, in the file; `None` if a piece
/// could not be read. `at` follows how far the reads are.
fn read_pieces(
    path: &std::path::Path,
    pieces: &[(u64, u64)],
    (window, kept): (usize, usize),
    at: &AtomicU64,
    mut each: impl FnMut(&[u8], std::ops::Range<usize>) -> Vec<(usize, usize)>,
) -> Option<Vec<(u64, u64)>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    {
        // FILE_FLAG_SEQUENTIAL_SCAN: the system need not keep what was read.
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut open, 0x0800_0000);
    }
    let mut file = open.open(path).ok()?;
    let longest = pieces
        .iter()
        .map(|(a, b)| b.saturating_sub(*a))
        .max()
        .unwrap_or(0);
    let mut bytes = vec![0u8; longest.min(window as u64) as usize];
    let mut spans = Vec::new();
    for &(start, end) in pieces {
        // `bytes` holds the file from `from`; its first `have` bytes are from the last read.
        let (mut from, mut have) = (start, 0);
        loop {
            let len = end.saturating_sub(from).min(window as u64) as usize;
            file.seek(SeekFrom::Start(from + have as u64)).ok()?;
            file.read_exact(&mut bytes[have..len]).ok()?;
            at.store(from + len as u64, Ordering::Relaxed);
            let last = from + len as u64 >= end;
            // The records whose markers are here and not in the next read's own part.
            let own =
                if from == start { 0 } else { BEFORE }..if last { usize::MAX } else { len - kept + BEFORE };
            for (a, b) in each(&bytes[..len], own) {
                spans.push((from + a as u64, from + b as u64));
            }
            if last {
                break;
            }
            bytes.copy_within(len - kept..len, 0);
            from += (len - kept) as u64;
            have = kept;
        }
    }
    Some(spans)
}

/// [`warm`]'s work, shared by its threads.
struct Warming {
    threads: usize,
    /// Containers met in this warm, by name.
    seen: Mutex<std::collections::HashSet<String>>,
    /// Shaders found, in the cache already, translated now, refused.
    counts: [std::sync::atomic::AtomicUsize; 4],
    /// How far into the file being read.
    at: AtomicU64,
    progress: Mutex<WarmProgress>,
}

impl Warming {
    fn snapshot(&self) -> WarmProgress {
        let [found, cached, translated, refused] = self.counts.each_ref().map(|c| c.load(Ordering::Relaxed));
        WarmProgress {
            found,
            cached,
            translated,
            refused,
            at: self.at.load(Ordering::Relaxed),
            ..self.progress.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    /// Warms the shaders of the records in `bytes` whose markers are in `own`: the spans of
    /// those that hold shader containers.
    fn shaders_in(&self, bytes: &[u8], own: std::ops::Range<usize>) -> Vec<(usize, usize)> {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        let records: Vec<_> = arclab_shader::sgd5::records(bytes)
            .filter(|r| own.contains(&r.offset))
            .collect();
        if records.is_empty() {
            return Vec::new();
        }
        let shader: Vec<AtomicBool> = records.iter().map(|_| AtomicBool::new(false)).collect();
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..self.threads.max(1) {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(r) = records.get(i) else { break };
                        // Other data packed the same way is not a shader.
                        let Some(code) = r.unpack().filter(|c| c.starts_with(b"DXBC")) else {
                            continue;
                        };
                        shader[i].store(true, Ordering::Relaxed);
                        let name = file_name(&code);
                        // A container met before (records repeat some) counts once.
                        if !self
                            .seen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(name.clone())
                        {
                            continue;
                        }
                        self.counts[0].fetch_add(1, Ordering::Relaxed);
                        let outcome = match in_cache(&name) {
                            Some(true) => 1,
                            Some(false) => 3,
                            None => {
                                let t = translate_now(&code);
                                to_cache(&name, &t);
                                if t.is_ok() { 2 } else { 3 }
                            }
                        };
                        self.counts[outcome].fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        records
            .iter()
            .zip(&shader)
            .filter(|(_, s)| s.load(Ordering::Relaxed))
            .map(|(r, _)| (r.offset.saturating_sub(BEFORE), r.end()))
            .collect()
    }
}

/// Translates every shader of the title's SGD5 files (its `.rpf` files under `game`) into the
/// cache, on `threads` threads, telling `report` how far it is about twice a second. The first
/// warm searches every file whole (a title's 150 GB, at the disk's speed) and lists where the
/// shaders are; later ones read only those places, and skip the files whose shaders are all in
/// the cache. The settings are the last run's (`last-settings.txt`), else the title's measured
/// ones; the card is opened for its wave size.
pub fn warm(game: &std::path::Path, threads: usize, report: &(dyn Fn(&WarmProgress) + Sync)) -> WarmProgress {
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
                Ok(m) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rpf")) => {
                    files.push((path, m));
                }
                _ => {}
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let warmed_list = cache_dir().map(|d| d.join(WARMED));
    let places_list = cache_root().map(|r| r.join(PLACES));
    let warmed = read_list(warmed_list.as_deref());
    let places = read_list(places_list.as_deref());
    let w = Warming {
        threads,
        seen: Mutex::default(),
        counts: Default::default(),
        at: AtomicU64::new(0),
        progress: Mutex::default(),
    };
    let finished = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                report(&w.snapshot());
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
        for (path, meta) in &files {
            let key = identity(game, path, meta);
            {
                let mut p = w.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.files += 1;
                p.file = path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                p.size = meta.len();
            }
            w.at.store(0, Ordering::Relaxed);
            let tell = |found: Option<usize>| {
                if found != Some(0) {
                    let mut p = w.progress.lock().unwrap_or_else(|e| e.into_inner());
                    let name = p.file.clone();
                    p.by_file.push((name, found));
                }
            };
            // The shaders a warmed file holds, and how many of them the translator refuses.
            let counted = warmed.get(&key).and_then(|v| {
                let mut n = v.split_whitespace().map(str::parse::<usize>);
                Some((n.next()?.ok()?, n.next()?.ok()?))
            });
            if let Some((n, refused)) = counted.filter(|(n, refused)| refused <= n) {
                w.counts[0].fetch_add(n, Ordering::Relaxed);
                w.counts[1].fetch_add(n - refused, Ordering::Relaxed);
                w.counts[3].fetch_add(refused, Ordering::Relaxed);
                w.at.store(meta.len(), Ordering::Relaxed);
                tell(Some(n));
                continue;
            }
            let known = places.get(&key).map(|p| read_places(p));
            let pieces = known.clone().unwrap_or_else(|| vec![(0, meta.len())]);
            let before = [0, 3].map(|k| w.counts[k].load(Ordering::Relaxed));
            let shaders = |bytes: &[u8], own: std::ops::Range<usize>| w.shaders_in(bytes, own);
            let Some(spans) = read_pieces(path, &pieces, (WINDOW, KEPT), &w.at, shaders) else {
                tell(None);
                continue;
            };
            let [found, refused] = [0, 3].map(|k| w.counts[k].load(Ordering::Relaxed));
            let (found, refused) = (found - before[0], refused - before[1]);
            tell(Some(found));
            if known.is_none() {
                add_to_list(places_list.as_deref(), &key, &write_places(spans));
            }
            add_to_list(warmed_list.as_deref(), &key, &format!("{found} {refused}"));
        }
        finished.store(true, Ordering::Relaxed);
    });
    WarmProgress {
        file: String::new(),
        ..w.snapshot()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A record as SGD5 files hold one, its container in a stored deflate block.
    fn record(name: &str, container: &[u8]) -> Vec<u8> {
        let len = container.len() as u16;
        let mut packed = vec![0x01];
        packed.extend_from_slice(&len.to_le_bytes());
        packed.extend_from_slice(&(!len).to_le_bytes());
        packed.extend_from_slice(container);
        let n = (packed.len() + 12) as u32;
        let mut out = vec![name.len() as u8 + 1];
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&[0, 0x32]);
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&0x000D_DCE7_u32.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&(container.len() as u32).to_le_bytes());
        out.extend(packed);
        out
    }

    /// What `warm` keeps of a read: the spans of the shader containers it owns.
    fn shaders(bytes: &[u8], own: std::ops::Range<usize>) -> Vec<(usize, usize)> {
        arclab_shader::sgd5::records(bytes)
            .filter(|r| own.contains(&r.offset))
            .filter(|r| r.unpack().is_some_and(|c| c.starts_with(b"DXBC")))
            .map(|r| (r.offset.saturating_sub(BEFORE), r.end()))
            .collect()
    }

    #[test]
    fn every_record_is_read_once_across_reads_and_places() {
        // 60 shaders and 20 other records, with filler between them, read 8 KiB at a time.
        let mut file = b"SGD5 header".to_vec();
        let mut ends = Vec::new();
        for i in 0..80u32 {
            file.extend(std::iter::repeat_n(0x5a, (i as usize * 37) % 300));
            let mut container = if i % 4 == 3 {
                b"OTHR".to_vec()
            } else {
                b"DXBC".to_vec()
            };
            container.extend((0..200 + i % 150).map(|k| (k ^ i) as u8));
            file.extend(record(&format!("PS_{i}"), &container));
            if i % 4 != 3 {
                ends.push(file.len() as u64);
            }
        }
        let path = std::env::temp_dir().join(format!("arclab-warm-{}.bin", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        let at = AtomicU64::new(0);
        let reads = (8192, 5000);
        let len = file.len() as u64;
        let spans = read_pieces(&path, &[(0, len)], reads, &at, shaders).unwrap();
        assert!(len > 4 * 8192, "the file takes several reads");
        assert_eq!(at.load(Ordering::Relaxed), len);
        let mut found: Vec<u64> = spans.iter().map(|s| s.1).collect();
        found.sort_unstable();
        assert_eq!(found, ends, "each shader once, whole");

        // Read again where the place list says: the same shaders.
        let places = read_places(&write_places(spans));
        assert_eq!(places.len(), 1, "shaders less than a MiB apart are one piece");
        assert!(places[0].1 == *ends.last().unwrap());
        let again = read_pieces(&path, &places, reads, &at, shaders).unwrap();
        assert_eq!(again.len(), 60);
        // A piece in the middle of the file, and no pieces at all.
        let middle = (ends[19], ends[39]);
        let some = read_pieces(&path, &[middle], reads, &at, shaders).unwrap();
        assert_eq!(some.len(), 20, "the shaders after the 20th, to the 40th");
        assert_eq!(read_pieces(&path, &[], reads, &at, shaders), Some(Vec::new()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(write_places(Vec::new()), "");
        assert_eq!(read_places(""), Vec::new());
    }
}
