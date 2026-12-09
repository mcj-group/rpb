//! Benchmark worker placement. Explicit masks override optional index pinning.
use affinity::{get_thread_affinity, set_thread_affinity};
use rayon::ThreadPoolBuilder;

fn selection(allowed: &[usize], policy: &str, mask: &str) -> Result<Option<(Vec<usize>, bool)>, String> {
    if !matches!(policy, "" | "none" | "index") {
        return Err("BENCH_PINNING must be none or index".into());
    }
    if !mask.is_empty() {
        let mut cpus = Vec::new();
        for part in mask.split(',') {
            let ends: Vec<_> = part.split('-').collect();
            let first = ends[0].parse::<usize>().map_err(|_| "Invalid BENCH_CPU_MASK")?;
            let last = match ends.len() {
                1 => first,
                2 => ends[1].parse::<usize>().map_err(|_| "Invalid BENCH_CPU_MASK")?,
                _ => return Err("Invalid BENCH_CPU_MASK".into()),
            };
            if last < first || last >= 1024 {
                return Err("Invalid BENCH_CPU_MASK range".into());
            }
            for cpu in first..=last {
                if !allowed.contains(&cpu) {
                    return Err(format!("BENCH_CPU_MASK CPU {cpu} is outside inherited affinity"));
                }
                cpus.push(cpu);
            }
        }
        cpus.sort_unstable();
        cpus.dedup();
        return Ok(Some((cpus, false)));
    }
    if policy == "index" {
        if allowed.is_empty() {
            return Err("Worker affinity mask is empty".into());
        }
        let mut cpus = allowed.to_vec();
        cpus.sort_unstable();
        cpus.dedup();
        return Ok(Some((cpus, true)));
    }
    Ok(None)
}

pub fn configured_builder() -> Result<ThreadPoolBuilder, String> {
    // Snapshot the creator's mask before any worker receives a singleton mask.
    let allowed = get_thread_affinity().map_err(|e| e.to_string())?;
    let policy = std::env::var("BENCH_PINNING").unwrap_or_default();
    let mask = std::env::var("BENCH_CPU_MASK").unwrap_or_default();
    let log_affinity = std::env::var("BENCH_AFFINITY_LOG").as_deref() == Ok("1");
    let selected = selection(&allowed, &policy, &mask)?;
    if policy == "index" && mask.is_empty() && !allowed.contains(&0) {
        return Err("BENCH_PINNING=index requires CPU 0 for the main thread, but it is outside inherited affinity".into());
    }
    Ok(ThreadPoolBuilder::new().start_handler(move |index| {
        if let Some((cpus, by_index)) = &selected {
            let worker_mask = if *by_index {
                let slot = index % cpus.len();
                &cpus[slot..slot + 1]
            } else {
                &cpus[..]
            };
            set_thread_affinity(worker_mask).expect("failed to apply benchmark worker affinity");
        }
        if log_affinity {
            let mut actual = get_thread_affinity().expect("failed to read benchmark worker affinity");
            actual.sort_unstable();
            let cpus = actual.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
            eprintln!("[worker-affinity] runtime=rayon worker={index} cpus=[{cpus}]");
        }
    }))
}

pub fn initialize() {
    let pin_main = std::env::var("BENCH_PINNING").as_deref() == Ok("index")
        && std::env::var("BENCH_CPU_MASK").unwrap_or_default().is_empty();
    // Build the pool with the full inherited mask first. Narrowing the main
    // thread earlier would also narrow worker discovery and default pool size.
    configured_builder()
        .expect("invalid benchmark affinity configuration")
        .build_global()
        .expect("failed to initialize Rayon benchmark pool");
    if pin_main {
        set_thread_affinity(&[0]).expect("failed to pin benchmark main thread to CPU 0");
    }
    if std::env::var("BENCH_AFFINITY_LOG").as_deref() == Ok("1") {
        let mut actual = get_thread_affinity().expect("failed to read benchmark main thread affinity");
        actual.sort_unstable();
        let cpus = actual.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
        eprintln!("[main-affinity] runtime=rayon cpus=[{cpus}]");
    }
}
