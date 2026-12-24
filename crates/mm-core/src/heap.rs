//! Handing freed heap memory back to the operating system.

/// Asks the allocator to return free memory to the OS. glibc keeps freed
/// chunks in its arenas, so without this a dropped image cache stays in the
/// process's resident memory. Elsewhere it does nothing.
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` has no preconditions; it only releases free
    // memory the allocator owns and is safe to call from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
}
