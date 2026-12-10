//! Routes `tracing` output to logcat under the `planetdesk` tag.
//!
//! Android has no stderr, so the default fmt writer vanishes. liblog is
//! linked directly to avoid pulling in another crate.

use std::io::{self, Write};
use std::sync::Once;
use tracing_subscriber::fmt::MakeWriter;

/// `android_LogPriority::ANDROID_LOG_INFO`.
const ANDROID_LOG_INFO: i32 = 4;
const TAG: &[u8] = b"planetdesk\0";

#[link(name = "log")]
extern "C" {
    fn __android_log_write(prio: i32, tag: *const u8, text: *const u8) -> i32;
}

fn log_line(line: &[u8]) {
    let mut text = Vec::with_capacity(line.len() + 1);
    text.extend_from_slice(line);
    text.push(0);
    unsafe {
        __android_log_write(ANDROID_LOG_INFO, TAG.as_ptr(), text.as_ptr());
    }
}

/// Buffers fmt fragments until a newline so each logcat entry is one event.
#[derive(Default)]
struct LogcatWriter {
    buf: Vec<u8>,
}

impl Write for LogcatWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            log_line(&line[..line.len() - 1]);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            log_line(&line);
        }
        Ok(())
    }
}

struct MakeLogcat;

impl<'a> MakeWriter<'a> for MakeLogcat {
    type Writer = LogcatWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogcatWriter::default()
    }
}

static INIT: Once = Once::new();

/// Writes one INFO line under our logcat tag, bypassing the `tracing` filters.
/// Used for one-shot facts that must be visible in `logcat -s planetdesk` even
/// long after they happened (the log buffer rotates past old lines).
pub fn note(text: &str) {
    log_line(text.as_bytes());
}

/// Installs the logcat subscriber once per process. Safe to call from any thread.
pub fn init() {
    INIT.call_once(|| {
        let filter = std::env::var("RUST_LOG")
            .ok()
            .and_then(|v| tracing_subscriber::EnvFilter::try_new(v).ok())
            .unwrap_or_else(|| tracing_subscriber::EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(MakeLogcat)
            .try_init();
    });
}
