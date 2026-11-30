//! Which console the title believes it runs on. Titles choose their settings by it
//! (resolution, memory budgets, effects), so ArcLab chooses: **Series S** by default, the
//! console built for a small price that still runs everything, because its settings suit a
//! low-end PC. Series X on request.
//!
//! The memory figures and names follow the VIctory projects' `victory-gpu/src/console.rs`.

use std::sync::atomic::{AtomicBool, Ordering};

const GIB: usize = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    SeriesX,
    SeriesS,
}

impl Console {
    /// Title memory in bytes: (GPU-optimal, standard). Series X in the advanced
    /// configuration; Series S has one range, counted as standard (7,776 MiB, the published
    /// console-mode figure).
    pub const fn title_memory(self) -> (usize, usize) {
        match self {
            Console::SeriesX => (10 * GIB, 7 * GIB / 2),
            Console::SeriesS => (0, 7_776 << 20),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Console::SeriesX => "Xbox Series X",
            Console::SeriesS => "Xbox Series S",
        }
    }
}

static SERIES_X: AtomicBool = AtomicBool::new(false);

/// Set before the title starts.
pub fn set(console: Console) {
    SERIES_X.store(console == Console::SeriesX, Ordering::Relaxed);
}

pub fn current() -> Console {
    if SERIES_X.load(Ordering::Relaxed) {
        Console::SeriesX
    } else {
        Console::SeriesS
    }
}
