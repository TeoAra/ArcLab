//! Binding the title's imports, and the log of its calls.
//!
//! Every import that goes through a thunk has a [`Binding`] in one process-wide table; the
//! thunk carries its index. [`on_call`] counts the call, writes down the first call of each
//! binding (in order) and the most recent calls, and says what serves it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use arclab_image::Image;
use arclab_image::tables::Import;
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, SetLastError};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

use crate::map::Mapped;
use crate::policy::{self, Rule};
use crate::thunk::{RETURN_VALUE, ThunkPage};
use crate::{LoadError, emulate};

/// What serves an import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The PC's own function, with the call's arguments untouched.
    Forward(usize),
    /// An ArcLab function with the same signature.
    Emulate(usize),
    /// A console function ArcLab serves (`arclab-system`).
    Provide(usize),
    /// Nothing: the call returns this value and sets the last error to
    /// `ERROR_CALL_NOT_IMPLEMENTED`.
    Missing(u64),
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Action::Forward(_) => "forwarded",
            Action::Emulate(_) => "emulated",
            Action::Provide(_) => "ArcLab",
            Action::Missing(_) => "missing",
        }
    }
}

/// One import that goes through a thunk.
#[derive(Debug)]
pub struct Binding {
    pub module: String,
    pub function: String,
    pub action: Action,
    calls: AtomicU64,
}

impl Binding {
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }
}

/// One call, as the log keeps it.
#[derive(Debug, Clone, Copy)]
pub struct CallRecord {
    pub index: usize,
    /// rcx, rdx, r8, r9.
    pub args: [u64; 4],
    /// The return address: where in the caller the call was made.
    pub caller: usize,
    pub thread: u32,
    /// Milliseconds since the first binding was made.
    pub millis: u64,
}

static TABLE: RwLock<Vec<Arc<Binding>>> = RwLock::new(Vec::new());
static FIRST: Mutex<Vec<CallRecord>> = Mutex::new(Vec::new());
static RECENT: Mutex<VecDeque<CallRecord>> = Mutex::new(VecDeque::new());
const RECENT_CALLS: usize = 64;
static START: OnceLock<Instant> = OnceLock::new();

/// Whether every call goes to the live trace, not only each function's first
/// (`arclab run --trace-all`).
static TRACE_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sends every call to the live trace (for the moments before a crash that leaves no report).
pub fn trace_all(on: bool) {
    TRACE_ALL.store(on, Ordering::Relaxed);
}

/// Adds a binding; returns its index (what its thunk carries).
pub fn register(module: &str, function: &str, action: Action) -> usize {
    START.get_or_init(Instant::now);
    let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
    table.push(Arc::new(Binding {
        module: module.to_owned(),
        function: function.to_owned(),
        action,
        calls: AtomicU64::new(0),
    }));
    table.len() - 1
}

/// A binding by index.
pub fn binding(index: usize) -> Option<Arc<Binding>> {
    TABLE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(index)
        .cloned()
}

/// Every binding, in index order.
pub fn bindings() -> Vec<Arc<Binding>> {
    TABLE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The first call of each binding called so far, in the order they came. `try_lock`:
/// the log may be read from an exception handler while a call holds it.
pub fn first_calls() -> Vec<CallRecord> {
    FIRST.try_lock().map(|v| v.clone()).unwrap_or_default()
}

/// The most recent calls, oldest first.
pub fn recent_calls() -> Vec<CallRecord> {
    RECENT
        .try_lock()
        .map(|v| v.iter().copied().collect())
        .unwrap_or_default()
}

/// The dispatcher's handler (see [`crate::thunk`]).
pub(crate) fn on_call(index: usize, saved: *mut u64, frame: *const usize) -> usize {
    let Some(b) = binding(index) else {
        // SAFETY: the dispatcher's frame holds the saved registers.
        unsafe { *saved = 0 };
        return RETURN_VALUE;
    };
    // SAFETY: the dispatcher saved four argument registers at `saved` and its frame
    // pointer holds the caller's return address one slot up.
    let (args, caller) = unsafe {
        (
            [*saved, *saved.add(1), *saved.add(2), *saved.add(3)],
            *frame.add(1),
        )
    };
    let record = CallRecord {
        index,
        args,
        caller,
        // SAFETY: no preconditions.
        thread: unsafe { GetCurrentThreadId() },
        millis: START.get().map_or(0, |s| s.elapsed().as_millis() as u64),
    };
    let first = b.calls.fetch_add(1, Ordering::Relaxed) == 0;
    if !first && TRACE_ALL.load(Ordering::Relaxed) {
        crate::live::line(&format!(
            "call: {} {} rcx={:#x} rdx={:#x} r8={:#x} r9={:#x} from {:#x}",
            b.module, b.function, args[0], args[1], args[2], args[3], caller
        ));
    }
    if first {
        crate::live::line(&format!(
            "first call: {} {} [{}] rcx={:#x} rdx={:#x} r8={:#x} r9={:#x} from {:#x}",
            b.module,
            b.function,
            b.action.label(),
            args[0],
            args[1],
            args[2],
            args[3],
            caller
        ));
        FIRST.lock().unwrap_or_else(|e| e.into_inner()).push(record);
    }
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        if recent.len() == RECENT_CALLS {
            recent.pop_front();
        }
        recent.push_back(record);
    }
    match b.action {
        Action::Forward(at) | Action::Emulate(at) | Action::Provide(at) => at,
        Action::Missing(value) => {
            // SAFETY: the saved slot is the dispatcher's; then the thread's last error.
            unsafe {
                *saved = value;
                SetLastError(ERROR_CALL_NOT_IMPLEMENTED);
            }
            RETURN_VALUE
        }
    }
}

/// What binding the imports came to.
#[derive(Debug, Default, Clone)]
pub struct BindSummary {
    /// Bound straight to the PC's runtime (no thunk).
    pub direct: usize,
    pub forwarded: usize,
    pub emulated: usize,
    /// Console functions ArcLab serves.
    pub provided: usize,
    pub missing: usize,
    /// Runtime or forwarded functions the PC does not have (bound as missing).
    pub not_on_pc: Vec<String>,
}

/// Binds every import of the image: writes into each import address table slot the
/// runtime function's address or the import's thunk.
pub fn bind(image: &Image, mapped: &Mapped) -> Result<BindSummary, LoadError> {
    let mut summary = BindSummary::default();
    let mut modules: HashMap<String, usize> = HashMap::new();
    let mut slots: Vec<(u32, usize)> = Vec::new(); // (IAT slot RVA, binding index)
    for module in image.imports()? {
        let lower = module.name.to_ascii_lowercase();
        for (j, function) in module.functions.iter().enumerate() {
            let slot = module.address_table_rva + 8 * j as u32;
            let label = function.label();
            let rule = policy::decide(&lower, &label);
            let host = |modules: &mut HashMap<String, usize>| -> Option<usize> {
                let handle = *modules
                    .entry(lower.clone())
                    .or_insert_with(|| load_pc_module(&module.name));
                (handle != 0).then(|| pc_function(handle, function)).flatten()
            };
            let action = match rule {
                Rule::Direct => match host(&mut modules) {
                    Some(address) => {
                        mapped.write(slot, address as u64);
                        summary.direct += 1;
                        continue;
                    }
                    None => {
                        summary.not_on_pc.push(format!("{} {label}", module.name));
                        Action::Missing(0)
                    }
                },
                Rule::Forward => match host(&mut modules) {
                    Some(address) => Action::Forward(address),
                    None => {
                        summary.not_on_pc.push(format!("{} {label}", module.name));
                        Action::Missing(0)
                    }
                },
                Rule::Library(address) => {
                    mapped.write(slot, address as u64);
                    summary.direct += 1;
                    continue;
                }
                Rule::Emulate(e) => Action::Emulate(emulate::address(e)),
                Rule::Provide(address) => Action::Provide(address),
                Rule::Missing(value) => Action::Missing(value),
            };
            match action {
                Action::Forward(_) => summary.forwarded += 1,
                Action::Emulate(_) => summary.emulated += 1,
                Action::Provide(_) => summary.provided += 1,
                Action::Missing(_) => summary.missing += 1,
            }
            slots.push((slot, register(&module.name, &label, action)));
        }
    }
    let indices: Vec<usize> = slots.iter().map(|&(_, index)| index).collect();
    let page = ThunkPage::new(&indices)?;
    for (i, &(slot, _)) in slots.iter().enumerate() {
        if !mapped.write(slot, page.address(i) as u64) {
            return Err(LoadError::Layout(
                "an import address table slot lies outside the image",
            ));
        }
    }
    Ok(summary)
}

/// Loads a module of the PC by the name the title imports it by (API sets resolve to their
/// host module). 0 if the PC has none.
fn load_pc_module(name: &str) -> usize {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated name.
    unsafe { LoadLibraryW(wide.as_ptr()) as usize }
}

/// A function or data export of a PC module, by name or ordinal.
fn pc_function(module: usize, function: &Import) -> Option<usize> {
    // SAFETY: a loaded module and a NUL-terminated name, or an ordinal in the low word.
    let address = unsafe {
        match function {
            Import::Name { name, .. } => {
                let c: Vec<u8> = name.bytes().chain(Some(0)).collect();
                GetProcAddress(module as _, c.as_ptr())
            }
            Import::Ordinal(n) => GetProcAddress(module as _, usize::from(*n) as *const u8),
        }
    };
    address.map(|f| f as usize)
}
