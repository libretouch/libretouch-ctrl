//! A second home for the log, because the journal is not one during boot.
//!
//! This device has no battery-backed clock. Until systemd-timesyncd restores
//! the recorded timestamp -- measured at 24 seconds into the boot -- the
//! realtime clock reads whatever the root filesystem was last stamped with,
//! and journald's journal for the boot *begins* at that correction. Everything
//! any unit logged before it is discarded: not filtered by the boot window,
//! not stamped into the past, simply absent from the only journal file, with
//! the runtime journal nowhere near its size limit.
//!
//! This unit starts right after the DRM module, around 13 seconds in, which
//! puts its entire startup -- the panel geometry it found, the animation it
//! loaded, and any reason it could not drive the display -- inside the window
//! that gets thrown away. Two separate hardware faults were diagnosed blind
//! because of it.
//!
//! The kernel ring buffer has none of those problems. It is stamped with the
//! monotonic clock, so a wrong RTC cannot affect it; printk to the console is
//! synchronous, so it cannot be truncated by a full UART buffer the way
//! journald's best-effort console forwarding is; and the image mounts pstore
//! over the device tree's ramoops region, so it survives a reset that takes
//! the journal with it.
//!
//! So the log goes to both. stderr remains the primary sink -- it is what
//! `journalctl -u libretouch-displayd` reads, and it keeps full structured
//! output -- and the kernel ring buffer is the copy that is still there when
//! the journal is not.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;

/// The identifier `dmesg` shows, since a write to `/dev/kmsg` carries no
/// record of who made it.
const TAG: &str = "libretouch-displayd";

/// Writes the log to stderr, and to the kernel ring buffer when it can.
#[derive(Clone)]
pub struct Tee {
    /// `None` when `/dev/kmsg` could not be opened. Not an error: the unit
    /// allows it explicitly, but the server also has to run from a shell
    /// during bring-up, where it may not be writable. Losing the copy is not
    /// a reason to lose the log.
    kmsg: Option<Arc<Mutex<File>>>,
}

impl Tee {
    /// Open the kernel ring buffer once, for the life of the process.
    #[must_use]
    pub fn new() -> Self {
        let kmsg = OpenOptions::new()
            .write(true)
            .open("/dev/kmsg")
            .ok()
            .map(|file| Arc::new(Mutex::new(file)));
        Self { kmsg }
    }

    /// Whether the ring-buffer copy is actually being written.
    ///
    /// Worth one line at startup: a silent downgrade to journal-only logging
    /// is exactly the failure this module exists to prevent, and finding out
    /// during the next incident is too late.
    #[must_use]
    pub fn reaches_kmsg(&self) -> bool {
        self.kmsg.is_some()
    }
}

impl Default for Tee {
    fn default() -> Self {
        Self::new()
    }
}

/// One event's worth of output.
///
/// `/dev/kmsg` is record-oriented: one `write` is one message, and a message
/// split across writes becomes several garbled lines in `dmesg`. The
/// formatter does not promise to deliver an event in a single call, so the
/// event is buffered here and handed over whole.
pub struct Event {
    buffer: Vec<u8>,
    kmsg: Option<Arc<Mutex<File>>>,
}

impl Write for Event {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        // stderr is the sink that must not be delayed or dropped, so it is
        // written straight through rather than at the end of the event.
        io::stderr().write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        let Some(kmsg) = self.kmsg.as_ref() else {
            return;
        };
        let line = String::from_utf8_lossy(&self.buffer);
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }

        // Formatted first, written once. /dev/kmsg is record-oriented and
        // write! issues one syscall per piece of the format string, so
        // writing directly to it turns a single event into "libretouch-
        // displayd", ": " and the message as three separate dmesg lines --
        // which is how this first went onto the device, with every message
        // body silently discarded.
        let record = format!("{TAG}: {line}\n");

        // Best effort throughout: a ring buffer that will not take the copy
        // must not take the process down with it, and must not turn one
        // failure into a second log line about failing to log.
        if let Ok(mut kmsg) = kmsg.lock() {
            let _ = kmsg.write_all(record.as_bytes());
        }
    }
}

impl<'a> MakeWriter<'a> for Tee {
    type Writer = Event;

    fn make_writer(&'a self) -> Self::Writer {
        Event {
            buffer: Vec::new(),
            kmsg: self.kmsg.clone(),
        }
    }
}
