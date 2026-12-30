//! Opt-in startup timings for local benchmarks. No document data is logged.
use std::{
    io::Write,
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub fn mark(event: &str) {
    static START: OnceLock<Option<Instant>> = OnceLock::new();
    if let Some(start) = START.get_or_init(|| {
        (std::env::var_os("RSPDF_TRACE_STARTUP").as_deref() == Some("1".as_ref()))
            .then(Instant::now)
    }) {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let _ = writeln!(
            std::io::stderr().lock(),
            "rspdf-startup,{event},{},{}",
            start.elapsed().as_micros(),
            wall.as_micros()
        );
    }
}
