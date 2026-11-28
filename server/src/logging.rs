//! Log lines in the Python format: `2026-11-27 10:00:00,123 INFO message` on stderr.

use log::{Level, LevelFilter, Log, Metadata, Record};

struct PyLogger;

impl Log for PyLogger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= Level::Info && m.target().starts_with("meshcore_mapper")
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let level = match r.level() {
            Level::Error => "ERROR",
            Level::Warn => "WARNING",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "DEBUG",
        };
        let t = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        eprintln!("{} {} {}", t, level, r.args());
    }

    fn flush(&self) {}
}

static LOGGER: PyLogger = PyLogger;

pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}
