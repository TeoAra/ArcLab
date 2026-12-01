//! The `arclab` command.
//!
//! - `inspect` reads the title's executable and prints what a loader needs from it
//!   (headers, sections, the system modules and functions it imports).
//! - `run` loads the title into this process and runs it under ArcLab's control (milestone
//!   1: it writes down the title's first calls and how the run ended).
//!
//! See `docs/roadmap.md` for what comes next.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use arclab_image::tables::ImportModule;
use arclab_image::{Image, dir};
use arclab_loader::run::{self, Outcome, RunOptions};

const USAGE: &str = "\
ArcLab, an Xbox Series compatibility layer built for the Intel Arc B580

usage:
  arclab inspect <title executable> [--functions]
  arclab run <title executable> [--seconds <n>] [--log <file>] [--trace-all]
  arclab warm <title folder>
  arclab play <title executable> [run options]

  inspect      reads the title's executable and prints its headers, sections and imports
  --functions  also lists every imported function
  run          loads the title and runs it under ArcLab's control, then reports its first
               calls and how the run ended (milestone 1)
  --seconds    how long the title may run (default 20)
  --log        where the report goes (default %LOCALAPPDATA%\\ArcLab\\logs\\run-<time>.txt)
  warm         translates every shader of the title into ArcLab's cache ahead of a run, showing
               how far it is (minutes the first time, seconds after)
  play         warm, then run the title (for a day unless --seconds says otherwise)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => {
            let Some(path) = args.get(1) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            run_title(Path::new(path), &args[2..])
        }
        Some("inspect") => {
            let Some(path) = args.get(1) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let functions = args.iter().skip(2).any(|a| a == "--functions");
            match inspect(Path::new(path), functions) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("arclab: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("warm") => {
            let Some(path) = args.get(1) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            warm(Path::new(path));
            ExitCode::SUCCESS
        }
        Some("play") => {
            let Some(path) = args.get(1) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let exe = Path::new(path);
            warm(exe.parent().unwrap_or(Path::new(".")));
            let mut rest = args[2..].to_vec();
            if option(&rest, "--seconds").is_none() {
                rest.extend(["--seconds".to_string(), "86400".to_string()]);
            }
            run_title(exe, &rest)
        }
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// `arclab warm <folder>`: every shader of the title translated into ArcLab's cache, the count
/// shown as it goes (the title's ~94,000 shaders take minutes once; a later warm reads the
/// cache in seconds, and runs find the shaders there instead of translating them at first use).
fn warm(folder: &Path) {
    use std::io::Write as _;
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .saturating_sub(1)
        .max(1);
    println!(
        "ArcLab: translating the title's shaders ahead of the run, on {threads} threads ({})",
        folder.display()
    );
    let started = std::time::Instant::now();
    let gb = |bytes: u64| bytes as f64 / 1e9;
    let report = |p: &arclab_gpu::translate::WarmProgress| {
        let secs = started.elapsed().as_secs();
        print!(
            "\r  {:<26} {:>5.1} / {:<5.1} GB   {:>6} shaders: {} new, {} in the cache, {} refused   \
             {}:{:02}   ",
            p.file,
            gb(p.at),
            gb(p.size),
            p.found,
            p.translated,
            p.cached,
            p.refused,
            secs / 60,
            secs % 60
        );
        let _ = std::io::stdout().flush();
    };
    let done = arclab_gpu::translate::warm(folder, threads, &report);
    println!(
        "\nArcLab: {} shaders ready ({} translated now, {} in the cache already, {} the translator \
         refuses) in {:.0} s",
        done.cached + done.translated,
        done.translated,
        done.cached,
        done.refused,
        started.elapsed().as_secs_f64()
    );
    for (file, found) in &done.by_file {
        match found {
            Some(n) => println!("  {file}: {n} shaders"),
            None => println!("  {file}: could not be read whole"),
        }
    }
}

/// The value after `--name`, if given.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// ArcLab's folder under `%LOCALAPPDATA%` (or the current directory without one).
fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join("ArcLab")
}

fn run_title(path: &Path, args: &[String]) -> ExitCode {
    let seconds = match option(args, "--seconds").map(str::parse::<u64>) {
        None => 20,
        Some(Ok(s)) if s > 0 => s,
        Some(_) => {
            eprintln!("arclab: --seconds takes a positive number");
            return ExitCode::from(2);
        }
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let log = option(args, "--log").map_or_else(
        || data_dir().join("logs").join(format!("run-{stamp}.txt")),
        PathBuf::from,
    );
    let path = match path.canonicalize() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("arclab: cannot find {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let live = log.with_extension("live.txt");
    arclab_loader::bind::trace_all(args.iter().any(|a| a == "--trace-all"));
    let options = RunOptions {
        seconds,
        workdir: data_dir().join("run"),
        live: Some(live.clone()),
    };
    println!("ArcLab: running {} for at most {seconds} s...", path.display());
    println!("live trace: {}", live.display());
    let report = match run::run(&path, &options) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("arclab: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("{}", report.text);
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match std::fs::write(&log, &report.text) {
        Ok(()) => println!("report written to {}", log.display()),
        Err(e) => eprintln!("arclab: cannot write {}: {e}", log.display()),
    }
    use std::io::Write;
    let _ = std::io::stdout().flush();
    // The title still lives in this process: end it at once, without its exit handlers.
    run::terminate(match report.outcome {
        Outcome::Returned(_) | Outcome::Exited { .. } => 0,
        Outcome::Crashed { .. } => 3,
        Outcome::TimedOut => 4,
    })
}

fn inspect(path: &Path, functions: bool) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let image = Image::parse(&bytes)?;
    let h = &image.header;
    let entry_section = image.section_of(h.entry_rva).map_or("none", |s| s.name.as_str());

    println!("{}", path.display());
    println!("  file           {:.1} MB", bytes.len() as f64 / 1e6);
    println!("  machine        x64 ({:#06x})", h.machine);
    println!("  image base     {:#x}", h.image_base);
    println!(
        "  entry point    RVA {:#x} (section {entry_section})",
        h.entry_rva
    );
    println!("  size of image  {:.1} MB", f64::from(h.size_of_image) / 1e6);
    println!(
        "  subsystem      {} ({})",
        h.subsystem,
        subsystem_name(h.subsystem)
    );
    println!(
        "  dll flags      {:#06x}{}",
        h.dll_characteristics,
        dll_flags(h.dll_characteristics)
    );
    println!(
        "  stack          {} KiB reserved, {} KiB committed",
        h.stack_reserve / 1024,
        h.stack_commit / 1024
    );
    println!(
        "  linked         {} (time stamp {:#x})",
        date(h.time_date_stamp),
        h.time_date_stamp
    );

    println!("\nsections ({}):", image.sections.len());
    println!(
        "  {:<10} {:>10} {:>12} {:>12} {:>5}",
        "name", "RVA", "mapped", "in file", "prot"
    );
    for s in &image.sections {
        println!(
            "  {:<10} {:>#10x} {:>12} {:>12} {:>5}",
            s.name,
            s.virtual_address,
            s.virtual_size,
            s.raw_size,
            s.protection()
        );
    }

    println!("\ndata directories:");
    for (i, d) in image.directories.iter().enumerate() {
        if d.rva != 0 && d.size != 0 {
            println!("  {:<22} RVA {:#10x}, {} bytes", dir::name(i), d.rva, d.size);
        }
    }

    let imports = image.imports()?;
    let delayed = image.delay_imports()?;
    print_modules("imports", &imports, functions);
    print_modules("delay-loaded imports", &delayed, functions);

    match image.exports()? {
        Some(e) => println!("\nexports: {} functions as {}", e.entries.len(), e.name),
        None => println!("\nexports: none"),
    }
    match image.tls()? {
        Some(t) => println!(
            "thread-local storage: {} bytes of template, {} callbacks",
            t.raw_data_end.saturating_sub(t.raw_data_start),
            t.callbacks.len()
        ),
        None => println!("thread-local storage: none"),
    }
    let r = image.relocations()?;
    println!(
        "base relocations: {} entries in {} blocks",
        r.entries - r.by_kind[0],
        r.blocks
    );
    Ok(())
}

fn print_modules(title: &str, modules: &[ImportModule], functions: bool) {
    let total: usize = modules.iter().map(|m| m.functions.len()).sum();
    println!("\n{title}: {} modules, {total} functions", modules.len());
    // Modules the title names more than once (one descriptor a library) are summed.
    let mut by_name: BTreeMap<String, Vec<&ImportModule>> = BTreeMap::new();
    for m in modules {
        by_name.entry(m.name.to_ascii_lowercase()).or_default().push(m);
    }
    for (name, parts) in &by_name {
        let count: usize = parts.iter().map(|m| m.functions.len()).sum();
        println!("  {name:<56} {count:>5}");
        if functions {
            for f in parts.iter().flat_map(|m| &m.functions) {
                println!("      {}", f.label());
            }
        }
    }
}

fn subsystem_name(subsystem: u16) -> &'static str {
    match subsystem {
        1 => "native",
        2 => "Windows GUI",
        3 => "Windows console",
        14 => "Xbox",
        _ => "other",
    }
}

fn dll_flags(flags: u16) -> String {
    let names = [
        (0x0020, "high-entropy VA"),
        (0x0040, "relocatable"),
        (0x0100, "NX compatible"),
        (0x4000, "control flow guard"),
        (0x8000, "terminal server aware"),
    ];
    let set: Vec<&str> = names
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, n)| *n)
        .collect();
    if set.is_empty() {
        String::new()
    } else {
        format!(" ({})", set.join(", "))
    }
}

/// A Unix time stamp as a UTC date (the civil-from-days algorithm).
fn date(stamp: u32) -> String {
    let days = i64::from(stamp) / 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_from_time_stamps() {
        assert_eq!(super::date(0), "1970-01-01");
        assert_eq!(super::date(0x5f00_0000), "2020-07-04");
        assert_eq!(super::date(1_700_000_000), "2023-11-14");
    }
}
