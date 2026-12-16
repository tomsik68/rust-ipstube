//! Heap diagnostics: free heap, the all-time low and the largest free block.
//! A falling "free" value means something grows; a small "largest" means fragmentation.

use std::time::Duration;

use esp_idf_svc::sys;

pub const LOG_INTERVAL: Duration = Duration::from_secs(60);

pub fn log(when: &str) {
    // SAFETY: plain reads of heap statistics; safe from any task.
    let (free, min, largest) = unsafe {
        (
            sys::esp_get_free_heap_size(),
            sys::esp_get_minimum_free_heap_size(),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_8BIT),
        )
    };
    log::info!("heap ({when}): free {free} B, lowest {min} B, largest block {largest} B");
}
