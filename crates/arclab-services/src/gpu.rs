//! What the services tell the graphics side. ArcLab's graphics side comes at milestone 3
//! (`docs/roadmap.md`); until then these are empty, and each says what it is for.

/// A file read into `[address, address + len)` is about to write title memory: the graphics
/// side, which keeps copies of title memory, must learn of it. Returns a guard held for the
/// read's duration.
pub fn kernel_writing(_address: usize, _len: usize) -> KernelWriting {
    KernelWriting
}

/// Held while the system writes title memory (see [`kernel_writing`]).
pub struct KernelWriting;

/// The system is about to write `[address, address + len)` of title memory (a DirectStorage
/// request's destination): the graphics side's copies of it will be stale.
pub fn kernel_will_write(_address: usize, _len: usize) {}

/// Title memory `[address, address + len)` was written by the system.
pub fn title_memory_written(_address: usize, _len: usize, _gpu: bool) {}

/// A diagnostics timeline (VIctory's); ArcLab measures elsewhere.
pub mod timeline {
    /// A span of the timeline, closed when dropped.
    pub struct Span;

    pub fn span(_what: &'static str) -> Span {
        Span
    }

    impl Span {
        /// Closes the span.
        pub fn end(self) {}
    }
}
