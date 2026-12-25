//! Subprocess tests let the real main thread reset Rayon and inspect exit JSON.

#[path = "../src/common/time_loop.rs"]
mod time_loop;

use rayon::ThreadPoolBuilder;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::fs;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ROUNDS: usize = 3;
const EXCLUDED: Duration = Duration::from_millis(300);

fn child(warmup: bool, workers: usize) {
    let pool = ThreadPoolBuilder::new().num_threads(workers).use_current_thread().build().unwrap();
    assert_eq!(rayon::current_thread_index(), Some(0));
    // Simulate loading that uses Rayon.
    pool.broadcast(|_| sleep(Duration::from_millis(1)));
    pool.install(|| sleep(EXCLUDED));
    let calls = Cell::new(0);
    let computation_ns = RefCell::new(Vec::new());
    let live = Rc::new(());
    let (last, mean) = time_loop::time_loop_with_setup(
        "test",
        ROUNDS,
        if warmup {
            Duration::from_millis(1)
        } else {
            Duration::ZERO
        },
        || {
            // The previous result (including warm-up) must be gone before setup.
            assert_eq!(Rc::strong_count(&live), 1);
            pool.install(|| sleep(EXCLUDED));
        },
        |_| {
            let start = Instant::now();
            // Ordinary serial code on either side of nested parallel work.
            sleep(Duration::from_millis(15));
            rayon::join(|| sleep(Duration::from_millis(5)), || sleep(Duration::from_millis(5)));
            sleep(Duration::from_millis(15));
            let elapsed = start.elapsed();
            if !warmup || calls.get() > 0 {
                computation_ns.borrow_mut().push(elapsed.as_nanos() as u64);
            }
            calls.set(calls.get() + 1);
            (calls.get(), Rc::clone(&live))
        },
        || pool.install(|| sleep(EXCLUDED)),
    );
    // Setup exceeds the warmup duration, so exactly one warmup is expected.
    assert_eq!(last.0, calls.get());
    assert_eq!(Rc::strong_count(&live), 2);
    drop(last);
    assert_eq!(calls.get(), ROUNDS + usize::from(warmup));
    let computation_ns = computation_ns.into_inner();
    assert_eq!(computation_ns.len(), ROUNDS);
    let inner_total: u64 = computation_ns.iter().sum();
    let reported_total = mean.as_nanos() as u64 * ROUNDS as u64;
    // Allow clock/call overhead and scheduling noise, but not the 300 ms final
    // cleanup that the old still-running Timer incorrectly included.
    assert!(reported_total + ROUNDS as u64 >= inner_total);
    assert!(
        reported_total < inner_total + EXCLUDED.as_nanos() as u64 / 2,
        "reported {reported_total} ns includes excluded work; compute was {inner_total} ns"
    );
    println!("test_measurements={}", json!(computation_ns));
    // Leave a substantial post-compute window for the separate exit snapshot.
    pool.install(|| sleep(EXCLUDED));
}

fn main() {
    if let Some(mode) = std::env::args().nth(1) {
        child(mode == "warmup", if mode == "single" { 1 } else { 2 });
        return;
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("rpb-timed-regions-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for mode in ["warmup", "no-warmup", "single"] {
        let workers = if mode == "single" { 1 } else { 2 };
        let directory = root.join(mode);
        fs::create_dir(&directory).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .arg(mode)
            .env("RAYON_STATS_DIR", &directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let measurements: Vec<u64> = serde_json::from_str(
            stdout
                .lines()
                .find_map(|line| line.strip_prefix("test_measurements="))
                .unwrap(),
        )
        .unwrap();
        let reports: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();

        if cfg!(feature = "sched-stats") {
            assert_eq!(reports.len(), 1, "{mode}: expected one exit JSON report");
            let pools: Value = serde_json::from_slice(&fs::read(&reports[0]).unwrap()).unwrap();
            let pools = pools.as_array().unwrap();
            assert_eq!(pools.len(), 1);
            let snapshots = pools[0]["snapshots"].as_array().unwrap();
            assert_eq!(
                snapshots.len(),
                ROUNDS + 1,
                "warmup/setup must not be recorded"
            );
            for (index, snapshot) in snapshots.iter().take(ROUNDS).enumerate() {
                assert_eq!(
                    snapshot["id"],
                    json!({
                        "kind": "user", "value": format!("test/iteration/{}", index + 1)
                    })
                );
                assert_eq!(snapshot["total"]["worker_count"], workers);
                // Both 15 ms serial phases must be attributed to worker zero.
                let main = &snapshot["workers"][0]["stats"];
                assert!(main["times_ns"]["working"].as_u64().unwrap() >= 30_000_000);
                assert!(main["observed_ns"].as_u64().unwrap().abs_diff(measurements[index]) < 10_000_000);
                let average = snapshot["total"]["observed_ns"].as_u64().unwrap() / workers;
                assert!(
                    average.abs_diff(measurements[index]) < 100_000_000,
                    "{mode}, round {}: observed {average} ns vs computation {} ns",
                    index + 1,
                    measurements[index]
                );
                for worker in snapshot["workers"].as_array().unwrap() {
                    let stats = &worker["stats"];
                    let accounted: u64 = stats["times_ns"]
                        .as_object()
                        .unwrap()
                        .values()
                        .map(|value| value.as_u64().unwrap())
                        .sum();
                    assert_eq!(accounted, stats["observed_ns"].as_u64().unwrap());
                }
            }
            assert_eq!(snapshots[ROUNDS]["id"], json!({"kind": "exit"}));
            assert!(
                snapshots[ROUNDS]["total"]["observed_ns"].as_u64().unwrap()
                    >= EXCLUDED.as_nanos() as u64
            );
        } else {
            assert!(
                reports.is_empty(),
                "disabled instrumentation must not emit JSON"
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}
