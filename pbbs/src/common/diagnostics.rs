// The benchmark driver calls finish after stopping the timer and capturing stats.
// Keep records process-wide since a Cilk continuation can change workers.
#[cfg(feature = "phase-stats")]
use std::time::{Duration, Instant};

#[cfg(feature = "phase-stats")]
static PHASES: std::sync::Mutex<Vec<(&'static str, Duration)>> = std::sync::Mutex::new(Vec::new());
#[cfg(feature = "progress")]
static COUNTS: std::sync::Mutex<Vec<(&'static str, usize)>> = std::sync::Mutex::new(Vec::new());

pub struct PhaseTimer {
    #[cfg(feature = "phase-stats")]
    last: Instant,
}

impl PhaseTimer {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "phase-stats")]
            last: Instant::now(),
        }
    }

    pub fn next(&mut self, _label: &'static str) {
        #[cfg(feature = "phase-stats")]
        {
            let now = Instant::now();
            PHASES.lock().unwrap().push((_label, now - self.last));
            self.last = now;
        }
    }
}

pub fn progress(_label: &'static str, _value: usize) {
    #[cfg(feature = "progress")]
    COUNTS.lock().unwrap().push((_label, _value));
}

// Discard warm-up events. Draining retains capacity for later iterations.
pub(super) fn finish(_name: &str, _iteration: usize) {
    #[cfg(feature = "phase-stats")]
    for (label, elapsed) in PHASES.lock().unwrap().drain(..) {
        if _iteration > 0 {
            eprintln!("[phase] {_name}/iteration/{_iteration} {label}={:.9} s", elapsed.as_secs_f64());
        }
    }
    #[cfg(feature = "progress")]
    for (label, value) in COUNTS.lock().unwrap().drain(..) {
        if _iteration > 0 {
            eprintln!("[progress] {_name}/iteration/{_iteration} {label}={value}");
        }
    }
}
