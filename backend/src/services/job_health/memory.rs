//! What the process allocator uses and what it keeps for reuse. Together with the resident set size,
//! this tells memory that is still in use from memory that was freed and not returned to the system.

/// Bytes in use and bytes kept free, over every arena. Only glibc reports them.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn heap() -> Option<(usize, usize)> {
    // SAFETY: mallinfo2 takes no arguments, locks each arena itself and returns plain integers.
    let info = unsafe { libc::mallinfo2() };
    Some((info.uordblks + info.hblkhd, info.fordblks))
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn heap() -> Option<(usize, usize)> {
    None
}

pub(super) fn render() -> String {
    let Some((used, retained)) = heap() else {
        return String::new();
    };
    format!(
        "# HELP nyxid_allocator_bytes Heap bytes in use, or freed and kept for reuse.\n\
         # TYPE nyxid_allocator_bytes gauge\n\
         nyxid_allocator_bytes{{state=\"in_use\"}} {used}\n\
         nyxid_allocator_bytes{{state=\"retained\"}} {retained}\n"
    )
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    #[test]
    fn a_live_allocation_counts_as_in_use() {
        const SIZE: usize = 512 << 20;
        let before = super::heap().unwrap().0;
        let block = std::hint::black_box(Vec::<u8>::with_capacity(SIZE));
        let during = super::heap().unwrap().0;
        assert!(during > before + SIZE / 2, "{before} {during}");
        drop(block);
        assert!(super::heap().unwrap().0 < during - SIZE / 2);
    }
}
