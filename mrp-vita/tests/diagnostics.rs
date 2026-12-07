use mrp_vita_host::diagnostics;
use std::path::Path;
use std::time::{Duration, Instant};

/// Reads the single rotated run log under `<dir>/logs/`, dropping its
/// `Run archive: <path>` identifying first line so callers see exactly the
/// event stream that used to live in `last-run.log`.
fn archive_body(dir: &Path) -> String {
    let entries: Vec<_> = std::fs::read_dir(dir.join("logs"))
        .unwrap_or_else(|e| panic!("no logs/ directory under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1, "expected exactly one run archive, found {entries:?}");
    let text = std::fs::read_to_string(&entries[0]).unwrap();
    assert!(text.starts_with("Run archive: "), "archive must keep its identifying header");
    text.split_once('\n').map(|(_, body)| body.to_string()).unwrap_or_default()
}

fn archive_len(dir: &Path) -> u64 {
    let entries: Vec<_> = std::fs::read_dir(dir.join("logs")).unwrap()
        .map(|e| e.unwrap().path()).collect();
    entries.first().map(|p| std::fs::metadata(p).unwrap().len()).unwrap_or(0)
}

#[test]
fn buffered_events_eventually_flush_and_explicit_error_flush_matches_archive() {
    let dir = std::env::temp_dir().join(format!("mrp-diagnostics-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("last-run.log");
    let panic = dir.join("panic.log");
    diagnostics::flush().unwrap(); // Safe when diagnostics are disabled.
    std::fs::write(&log, b"previous run stale tail").unwrap();
    diagnostics::init(&log).unwrap();
    // The legacy duplicate file must not survive: the rotated archive under
    // logs/ is the single destination, and it carries the same event stream.
    assert!(!log.exists(), "last-run.log must no longer be generated");
    assert!(archive_body(&dir).is_empty());
    assert!(!archive_body(&dir).contains("previous run stale tail"));
    diagnostics::record("ordinary idle event eventually written");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if archive_body(&dir).contains("ordinary idle event") { break; }
        assert!(Instant::now() < deadline, "idle log never flushed");
        std::thread::sleep(Duration::from_millis(10));
    }
    // No severity parser or repeated-warning suppression may swallow new errors.
    diagnostics::record("warning: repeated");
    diagnostics::record("warning: repeated");
    diagnostics::record("new error: distinct failure");
    diagnostics::flush().unwrap();
    let text = archive_body(&dir);
    assert!(text.contains("new error: distinct failure"));
    assert_eq!(text.matches("warning: repeated").count(), 2);
    assert!(!text.contains("previous run stale tail"));
    assert_eq!(diagnostics::init(&log).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(archive_body(&dir), text);
    assert!(!log.exists());

    let writers: Vec<_> = (0..4).map(|writer| std::thread::spawn(move || {
        for event in 0..25 { diagnostics::record(&format!("producer={writer} event={event};")); }
    })).collect();
    for writer in writers { writer.join().unwrap(); }
    diagnostics::flush().unwrap();
    let text = archive_body(&dir);
    for writer in 0..4 {
        for event in 0..25 {
            assert_eq!(text.matches(&format!("producer={writer} event={event};")).count(), 1);
        }
    }

    #[cfg(feature = "skymrp")]
    {
        diagnostics::connect_core();
        let mut worker = mrp_vita_host::worker::Worker::spawn(dir.join("missing.mrp")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = worker.try_finish() { assert!(result.is_err()); break; }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        diagnostics::flush().unwrap();
        let text = archive_body(&dir);
        assert!(text.contains("worker loading"));
        assert!(text.contains("worker result Err"));
    }

    let previous = std::panic::take_hook();
    diagnostics::install_panic_log(&panic);
    assert!(std::panic::catch_unwind(|| panic!("diagnostic panic fixture")).is_err());
    std::panic::set_hook(previous);
    assert!(std::fs::read_to_string(&panic).unwrap().contains("diagnostic panic fixture"));
    assert!(!archive_body(&dir).contains("diagnostic panic fixture"));
    let _ = archive_len(&dir);
}
