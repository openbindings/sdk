//! What a server may miss of our side's last frames, and only on Windows.
//!
//! Our side ends a connection with its last frame (GOAWAY or `RST_STREAM`) and then closes the
//! socket. If the server was still sending, some of its bytes are unread then, and the system
//! answers them with a TCP reset. Linux and macOS still give the server what had arrived before
//! that reset. Windows drops it if the server has not read it yet, and the server's next read
//! ends with WSAECONNABORTED or WSAECONNRESET. HTTP/2 allows for it (RFC 9113, 5.4.1).
//!
//! This is for servers that are still sending. A test whose server is silent when our side
//! closes requires the frame everywhere.
#![allow(dead_code)]
use std::io::{self, ErrorKind, Write as _};

/// Whether Windows may have dropped the frame `what`, which the server did not see: `end` is
/// how its reading ended, `None` for a plain end.
pub fn dropped(what: &str, end: Option<ErrorKind>) -> bool {
    let dropped = dropped_on(cfg!(windows), end);
    if dropped {
        say(what);
    }
    dropped
}

/// Past the captured output, so that the log of a run that passes shows it too.
pub fn say(what: &str) {
    let _ = writeln!(io::stderr(), "MEASURED Windows dropped {what}");
}

pub fn dropped_on(windows: bool, end: Option<ErrorKind>) -> bool {
    let cut = matches!(
        end,
        Some(ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset)
    );
    windows && cut
}

/// The kind of a system's error number, 0 for none.
pub fn kind(errno: i32) -> Option<ErrorKind> {
    match errno {
        0 => None,
        // Winsock's numbers, which nothing else uses.
        10053 => Some(ErrorKind::ConnectionAborted),
        10054 => Some(ErrorKind::ConnectionReset),
        other => Some(io::Error::from_raw_os_error(other).kind()),
    }
}
