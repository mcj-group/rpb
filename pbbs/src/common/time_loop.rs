use std::time::Duration;
// ============================================================================
// This code is part of RPB.
// ----------------------------------------------------------------------------
// MIT License
//
// Copyright (c) 2023-present Javad Abdi, Mark C. Jeffrey
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
// ============================================================================


use parlay::Timer;

#[path = "perf_control.rs"]
mod perf_control;

#[allow(dead_code)]
#[path = "diagnostics.rs"]
pub(crate) mod diagnostics;


/// Time a computation that returns a fresh result. Only the last result survives.
#[allow(dead_code)]
pub fn time_loop<R>(
    name: &str,
    rounds: usize,
    delay: Duration,
    mut runf: impl FnMut() -> R,
) -> (R, Duration) {
    time_loop_with_setup(name, rounds, delay, || (), |_| runf(), || {})
}

/// Drop the previous result before setup, including across the warm-up boundary.
/// Each run borrows the input returned by initf. Only runf is timed. Setup,
/// input cleanup and reporting stay outside the per-iteration timer and
/// scheduler snapshots. Call from the main thread registered as worker 0,
/// outside an active job. Finish all parallel work before returning from runf.
pub fn time_loop_with_setup<I, R>(
    name: &str,
    rounds: usize,
    delay: Duration,
    mut initf: impl FnMut() -> I,
    mut runf: impl FnMut(&mut I) -> R,
    mut endf: impl FnMut(),
) -> (R, Duration) {
    assert!(rounds > 0, "at least one measured round is required");
    let mut result = None;
    let mut t = Timer::new(name);
    let mut ot = Timer::new("OutLoopTime");

    t.start();
    while t.total_time() < delay {
        drop(result.take());
        let mut input = initf();
        result = Some(runf(&mut input));
        diagnostics::finish(name, 0);
        endf();
    }
    t.reset();

    let mut perf = perf_control::PerfControl::connect();
    ot.start();
    for _iteration in 0..rounds {
        drop(result.take());
        let mut input = initf();
        // Discard loading, warm-up, and work between measured iterations.
        #[cfg(feature = "sched-stats")]
        drop(rayon::sched_stats::snapshot_and_reset());

        if let Some(p) = &mut perf { p.command(b"enable\n"); }
        let mut measure = || {
            t.start();
            let current = runf(&mut input);
            (current, t.stop())
        };
        // Include serial phases on worker 0 without scheduling an extra task.
        // Enter and leave the accounting guard outside the wall timer.
        #[cfg(feature = "sched-stats")]
        let (current, elapsed) = rayon::sched_stats::with_work(&mut measure);
        #[cfg(not(feature = "sched-stats"))]
        let (current, elapsed) = measure();

        if let Some(p) = &mut perf { p.command(b"disable\n"); }
        // Capture before printing or cleanup, with all instrumentation calls
        // outside the wall timer. The automatic exit snapshot remains separate.
        #[cfg(feature = "sched-stats")]
        {
            let snapshots = rayon::sched_stats::snapshot_and_reset();
            rayon::sched_stats::record_snapshots(
                &snapshots,
                &format!("{name}/iteration/{}", _iteration + 1),
            ).expect("failed to record Rayon computation statistics");
        }

        result = Some(current);
        diagnostics::finish(name, _iteration + 1);
        t.report(elapsed, "");
        endf();
    }
    ot.stop();
    ot.total();

    let last = result.expect("missing measured result");
    (last, t.total_time() / rounds as u32)
}
