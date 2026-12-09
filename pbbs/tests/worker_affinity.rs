//! Each policy runs in a subprocess so masks and environment cannot leak.
#[path = "../src/common/worker_affinity.rs"]
mod worker_affinity;

fn child(mode: &str) {
    let all = affinity::get_thread_affinity().unwrap();
    assert!(all.len() >= 3, "affinity test needs three available CPUs");
    let allowed = vec![all[0], all[2]];
    affinity::set_thread_affinity(&allowed).unwrap();
    std::env::remove_var("BENCH_PINNING");
    std::env::remove_var("BENCH_CPU_MASK");
    match mode {
        "index" => {
            std::env::set_var("BENCH_PINNING", "index");
            if !allowed.contains(&0) {
                assert!(worker_affinity::configured_builder().unwrap_err().contains("CPU 0"));
                return;
            }
        }
        "no-zero" => {
            affinity::set_thread_affinity(&[all[1], all[2]]).unwrap();
            std::env::set_var("BENCH_PINNING", "index");
            assert!(worker_affinity::configured_builder().unwrap_err().contains("CPU 0"));
            return;
        }
        "explicit" => {
            std::env::set_var("BENCH_PINNING", "index");
            std::env::set_var("BENCH_CPU_MASK", format!("{},{}", allowed[0], allowed[1]));
        }
        "outside" => {
            std::env::set_var("BENCH_CPU_MASK", all[1].to_string());
            assert!(worker_affinity::configured_builder().is_err());
            return;
        }
        "invalid" => {
            std::env::set_var("BENCH_PINNING", "typo");
            assert!(worker_affinity::configured_builder().is_err());
            return;
        }
        "none" => {}
        _ => panic!("unknown test mode"),
    }
    std::env::set_var("RAYON_NUM_THREADS", "5");
    worker_affinity::initialize();
    let masks = rayon::broadcast(|ctx| (ctx.index(), affinity::get_thread_affinity().unwrap()));
    assert_eq!(masks.len(), 5);
    for (index, actual) in masks {
        let expected = if mode == "index" { vec![allowed[index % allowed.len()]] } else { allowed.clone() };
        assert_eq!(actual, expected, "worker {index}, mode {mode}");
    }
    let expected_main = if mode == "index" { vec![0] } else { allowed };
    assert_eq!(affinity::get_thread_affinity().unwrap(), expected_main, "main thread affinity");
}

fn main() {
    if let Some(mode) = std::env::args().nth(1) {
        child(&mode);
        return;
    }
    for mode in ["none", "index", "explicit", "outside", "invalid", "no-zero"] {
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .arg(mode).status().unwrap().success(), "failed mode {mode}");
    }
    println!("worker affinity: all startup, precedence, sparse-mask, oversubscription and rejection checks passed");
}
