//! The daemon's log lines: each with the time, so "it came minutes late" can be checked
//! afterwards. No prompt or reply text goes in here, only ids and states.

/// `eprintln!`, with the local date and time in front. In the daemon, stderr is the log.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("{} {}", $crate::logline::stamp($crate::now_ms()), format_args!($($arg)*))
    };
}

/// "2026-12-24 10:25:46.123", local time.
pub fn stamp(ms: u64) -> String {
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: `tm` is plain data, and localtime_r only writes into it.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, ms % 1000
    )
}

/// The log is started over past this size; the one before is kept beside it.
const LOG_MAX: u64 = 4 * 1024 * 1024;

/// Keep `path` from growing for ever: a big one is copied to `<path>.1` and emptied in
/// place (the daemon's stderr is open on it, appending).
pub fn rotate(path: &std::path::Path) {
    rotate_at(path, LOG_MAX);
}

fn rotate_at(path: &std::path::Path, max: u64) {
    if !std::fs::metadata(path).is_ok_and(|m| m.len() > max) {
        return;
    }
    let mut old = path.as_os_str().to_owned();
    old.push(".1");
    if std::fs::copy(path, old).is_ok() {
        let _ = std::fs::OpenOptions::new().write(true).open(path).and_then(|f| f.set_len(0));
    }
}

/// The start of a session's id: enough to tell sessions apart in the log.
pub fn short(sid: &str) -> &str {
    sid.get(..8).unwrap_or(sid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_dated() {
        let s = stamp(1_798_106_486_190);
        assert!(s.starts_with("2026-12-2") && s.ends_with(".190") && s.len() == 23, "{s}");
    }

    #[test]
    fn a_big_log_starts_over_and_appending_goes_on() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("claude-deck-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daemon.log");
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        f.write_all(b"0123456789").unwrap();
        rotate_at(&path, 10);
        assert_eq!(std::fs::read(&path).unwrap().len(), 10, "not too big yet");
        rotate_at(&path, 9);
        f.write_all(b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("daemon.log.1")).unwrap(), b"0123456789");
        let _ = std::fs::remove_dir_all(dir);
    }
}
