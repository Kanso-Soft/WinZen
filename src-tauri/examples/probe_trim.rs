#[repr(C)]
struct PROCESS_MEMORY_COUNTERS {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "psapi")]
extern "system" {
    fn GetProcessMemoryInfo(
        process: *mut std::ffi::c_void,
        ppsmc: *mut PROCESS_MEMORY_COUNTERS,
        cb: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn SetProcessWorkingSetSize(
        h_process: *mut std::ffi::c_void,
        dw_minimum_working_set_size: usize,
        dw_maximum_working_set_size: usize,
    ) -> i32;
}

fn get_working_set_mb() -> f64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    unsafe {
        let cur = GetCurrentProcess();
        if GetProcessMemoryInfo(cur, &mut pmc, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32) != 0 {
            pmc.working_set_size as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

fn main() {
    println!("=== LIVE SIMULATION: Safe Working Set Trim (RAM Trim in Tray) ===");

    // 1. Initial baseline
    let baseline_mb = get_working_set_mb();
    println!("1. Baseline Working Set: {:.2} MB", baseline_mb);

    // 2. Simulate heavy active UI workload (allocating and dirtying 64 MB of heap memory)
    println!("2. Simulating active WebView2 / UI workload (+64 MB heap)...");
    let mut heavy_buffer: Vec<u8> = vec![0u8; 64 * 1024 * 1024];
    for (i, byte) in heavy_buffer.iter_mut().enumerate() {
        *byte = (i % 255) as u8; // dirty every page
    }
    let loaded_mb = get_working_set_mb();
    println!("   Active Working Set under load: {:.2} MB", loaded_mb);

    // 3. Simulate window hiding to tray and triggering SetProcessWorkingSetSize(..., usize::MAX, usize::MAX)
    println!("3. Simulating window minimize to tray -> executing SetProcessWorkingSetSize(cur, MAX, MAX)...");
    let res = unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX)
    };
    assert_ne!(res, 0, "SetProcessWorkingSetSize failed!");

    // 4. Measure Working Set after trim
    let trimmed_mb = get_working_set_mb();
    println!("4. Post-Trim Working Set: {:.2} MB", trimmed_mb);

    let freed_mb = loaded_mb - trimmed_mb;
    let reduction_pct = (freed_mb / loaded_mb) * 100.0;
    println!("===============================================================");
    println!("RESULT: Reclaimed {:.2} MB of physical RAM ({:.1}% reduction)!", freed_mb, reduction_pct);
    println!("Memory retained by host: only {:.2} MB in idle tray state!", trimmed_mb);
    println!("Status: 100% SUCCESS");

    // Prevent optimizer from discarding heavy_buffer before the end
    std::hint::black_box(heavy_buffer[0]);
}
