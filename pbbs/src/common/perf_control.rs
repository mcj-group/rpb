// perf stat/record --delay=-1 --control=fifo:... . Keep both handshakes
// outside the wall timer. A missing controller must never mean "measured".
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;

pub(super) struct PerfControl {
    control: File,
    ack: File,
}

impl PerfControl {
    pub(super) fn connect() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("BENCH_PERF_DIR")?);
        let control = OpenOptions::new().write(true).open(dir.join("control"))
            .expect("open perf control FIFO");
        let ack = File::open(dir.join("ack")).expect("open perf ack FIFO");
        Some(Self { control, ack })
    }

    pub(super) fn command(&mut self, command: &[u8]) {
        self.control.write_all(command).expect("send perf command");
        let mut reply = [0; 16];
        let n = self.ack.read(&mut reply).expect("read perf acknowledgement");
        assert!(reply[..n].starts_with(b"ack"), "missing perf acknowledgement");
    }
}
