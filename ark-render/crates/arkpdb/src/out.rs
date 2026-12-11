//! BrokenPipe-safe stdout helpers and macros so piping `pdbscan` to `head`/`Select-Object` exits 0 silently.
use std::fmt;
use std::io::{self, Write};

/// Write formatted text to stdout; exit 0 silently on `BrokenPipe` instead of panicking.
pub fn write_stdout(args: fmt::Arguments<'_>, newline: bool) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let res = if newline {
        writeln!(lock, "{args}")
    } else {
        write!(lock, "{args}")
    };
    handle_stdout_result(res);
}

/// Write a pre-formatted string slice to stdout; exit 0 silently on `BrokenPipe`.
pub fn write_str_stdout(s: &str) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let res = lock.write_all(s.as_bytes()).and_then(|()| lock.flush());
    handle_stdout_result(res);
}

fn handle_stdout_result(res: io::Result<()>) {
    if let Err(e) = res {
        if e.kind() == io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        let _ = writeln!(io::stderr(), "stdout write error: {e}");
        std::process::exit(1);
    }
}

#[macro_export]
macro_rules! outln {
    () => {
        $crate::out::write_stdout(format_args!(""), true)
    };
    ($($arg:tt)*) => {
        $crate::out::write_stdout(format_args!($($arg)*), true)
    };
}

#[macro_export]
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::out::write_stdout(format_args!($($arg)*), false)
    };
}
