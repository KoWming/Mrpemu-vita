//! Opt-in bounded device log. No framebuffer or per-instruction tracing.
//!
//! Normal events are buffered in memory and flushed asynchronously on a Core 2
//! background worker, without `sync_data`. Call [`request_flush`] to wake the
//! worker without blocking; call [`flush`] at error/stop/exit boundaries.
//! Process abort can lose pending normal events. The independent panic hook
//! retains its synchronous file.
use std::{
    fmt::Write as _,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{Arc, Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};
const LIMIT: u64 = 512 * 1024;
const LINE_LIMIT: usize = 2048;
const BUFFER_LIMIT: usize = 16 * 1024;
const MAX_PENDING_BUFFER: usize = BUFFER_LIMIT * 4;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const LIMIT_MARKER: &[u8] = b"[log limit reached; further events omitted]\n";
static LOG: OnceLock<Arc<Log>> = OnceLock::new();
static INIT: Mutex<()> = Mutex::new(());

struct PendingLog {
    started: Instant,
    bytes: u64,
    capped: bool,
    flush_requested: bool,
    shutdown: bool,
    pending: Vec<u8>,
}

struct LogSink {
    // Exactly one destination is active. `archive` (logs/run-<stamp>-<seq>.log)
    // is preferred because it is rotated and keeps run history; the plain
    // `primary` file is only opened as a fallback when the logs/ directory
    // cannot be created, so the device never holds two identical copies.
    file: Option<File>,
    archive: Option<File>,
    inflight: Vec<u8>,
    // Per-file progress allows a failed/partial write to be retried without
    // duplicating bytes already accepted by either destination.
    file_written: usize,
    archive_written: usize,
}

struct Log {
    // Pure in-memory buffer lock: never performs filesystem I/O while held,
    // so Core 0 (render) and Core 1 (mrp-core) never block on slow ux0: writes.
    pending: Mutex<PendingLog>,
    wake: Condvar,
    io: Mutex<LogSink>,
}

impl Log {
    fn new(file: Option<File>, archive: Option<File>) -> Self {
        Self {
            pending: Mutex::new(PendingLog {
                started: Instant::now(),
                bytes: 0,
                capped: false,
                flush_requested: false,
                shutdown: false,
                pending: Vec::with_capacity(MAX_PENDING_BUFFER),
            }),
            wake: Condvar::new(),
            io: Mutex::new(LogSink {
                file,
                archive,
                inflight: Vec::with_capacity(MAX_PENDING_BUFFER),
                file_written: 0,
                archive_written: 0,
            }),
        }
    }

    fn append(&self, message: &str) {
        let mut text = String::with_capacity(message.len().min(LINE_LIMIT) + 24);
        let notify = {
            let Ok(mut p) = self.pending.lock() else { return; };
            if p.capped { return; }
            let _ = write!(&mut text, "[{}ms] ", p.started.elapsed().as_millis());
            for c in message.chars().take(LINE_LIMIT) {
                match c {
                    '\n' => text.push_str("\\n"),
                    '\r' => text.push_str("\\r"),
                    '\0' => text.push_str("\\0"),
                    _ => text.push(c),
                }
            }
            text.push('\n');
            let capped = p.bytes + text.len() as u64 > LIMIT;
            let event = if capped { LIMIT_MARKER } else { text.as_bytes() };
            if p.pending.len() + event.len() > MAX_PENDING_BUFFER {
                // Background flush is behind or storage is unavailable: drop the event
                // cleanly to keep memory bounded and make sure the flush worker wakes.
                let should_notify = !p.flush_requested;
                p.flush_requested = true;
                should_notify
            } else {
                p.pending.extend_from_slice(event);
                p.capped = capped;
                if !capped { p.bytes += event.len() as u64; }
                if p.pending.len() >= BUFFER_LIMIT {
                    let should_notify = !p.flush_requested;
                    p.flush_requested = true;
                    should_notify
                } else {
                    false
                }
            }
        };
        if notify {
            self.wake.notify_one();
        }
    }

    fn request_flush(&self) {
        let notify = if let Ok(mut p) = self.pending.lock() {
            let should_notify = !p.flush_requested;
            p.flush_requested = true;
            should_notify
        } else {
            false
        };
        if notify {
            self.wake.notify_one();
        }
    }

    fn request_shutdown(&self) {
        if let Ok(mut p) = self.pending.lock() {
            p.shutdown = true;
            p.flush_requested = true;
        }
        self.wake.notify_all();
    }

    fn wait_for_flush(&self, timeout: Duration) -> bool {
        let Ok(p) = self.pending.lock() else { return false; };
        let Ok((mut p, _)) = self.wake.wait_timeout_while(p, timeout, |p| !p.flush_requested && !p.shutdown) else {
            return false;
        };
        p.flush_requested = false;
        !p.shutdown
    }

    /// Best-effort non-blocking flush for panic hooks: uses `try_lock()` so a panic
    /// occurring while holding either diagnostics mutex can never deadlock.
    fn try_flush_on_panic(&self) {
        let Ok(mut sink_guard) = self.io.try_lock() else { return; };
        let sink = &mut *sink_guard;
        if sink.inflight.is_empty() {
            let Ok(mut p) = self.pending.try_lock() else { return; };
            if p.pending.is_empty() {
                return;
            }
            std::mem::swap(&mut sink.inflight, &mut p.pending);
            p.pending.clear();
        }
        if let Some(file) = &mut sink.file {
            let _ = write_pending(file, &sink.inflight, &mut sink.file_written);
            let _ = file.flush();
        }
        if let Some(file) = &mut sink.archive {
            let _ = write_pending(file, &sink.inflight, &mut sink.archive_written);
            let _ = file.flush();
        }
        sink.inflight.clear();
        sink.file_written = 0;
        sink.archive_written = 0;
    }

    fn flush(&self) -> io::Result<()> {
        let mut sink_guard = self.io.lock().map_err(|_| io::Error::other("diagnostics io lock poisoned"))?;
        let sink = &mut *sink_guard;
        // At most two passes: pass 0 finishes any previously retried batch,
        // pass 1 drains and writes the current pending snapshot.
        for pass in 0..2 {
            if sink.inflight.is_empty() {
                let mut p = self.pending.lock().map_err(|_| io::Error::other("diagnostics log lock poisoned"))?;
                if p.pending.is_empty() {
                    return Ok(());
                }
                std::mem::swap(&mut sink.inflight, &mut p.pending);
                p.pending.clear();
            }
            let primary = if let Some(file) = &mut sink.file {
                write_pending(file, &sink.inflight, &mut sink.file_written)
            } else {
                Ok(())
            };
            let archive = if let Some(file) = &mut sink.archive {
                write_pending(file, &sink.inflight, &mut sink.archive_written)
            } else {
                Ok(())
            };
            primary?;
            archive?;
            sink.inflight.clear();
            sink.file_written = 0;
            sink.archive_written = 0;
            if pass == 1 {
                break;
            }
            // If pass 0 drained a fresh snapshot (not a retry), we're already caught up unless more arrived.
            let has_more = self.pending.lock().map(|p| !p.pending.is_empty()).unwrap_or(false);
            if !has_more {
                break;
            }
        }
        Ok(())
    }
}
fn write_pending(file: &mut File, pending: &[u8], written: &mut usize) -> io::Result<()> {
    while *written < pending.len() {
        match file.write(&pending[*written..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "diagnostic write returned zero")),
            Ok(n) => *written += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn new_archive(path: &Path) -> Option<File> {
    let dir = path.parent()?.join("logs");
    std::fs::create_dir_all(&dir).ok()?;

    // Retain only the latest 4 existing run files so that adding the new one keeps at most 5 files.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut files: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.starts_with("run-") && name.ends_with(".log")
            })
            .collect();
        files.sort_by(|a, b| {
            let time_a = a.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            let time_b = b.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            time_a.cmp(&time_b).then_with(|| a.file_name().cmp(&b.file_name()))
        });
        if files.len() >= 5 {
            let to_remove = files.len() - 4;
            for file in files.iter().take(to_remove) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    for sequence in 0..32 {
        let target = dir.join(format!("run-{stamp}-{sequence}.log"));
        match OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut file) => {
                let _ = writeln!(file, "Run archive: {}", target.display());
                return Some(file);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}
/// Picks the log destinations for `path` (the legacy single-file location).
///
/// Returns `(primary, archive)`. The archive under `<dir>/logs/` wins whenever it
/// can be created, and the legacy file is then removed, so a device never stores
/// the same bytes twice. Only when the `logs/` directory cannot be created does
/// the legacy file become the primary destination.
fn open_destinations(path: &Path) -> io::Result<(Option<File>, Option<File>)> {
    let archive = new_archive(path);
    if archive.is_some() {
        // Reclaim the duplicate left by earlier versions (best effort).
        let _ = std::fs::remove_file(path);
        return Ok((None, archive));
    }
    let file = OpenOptions::new().create(true).write(true).truncate(true).open(path)?;
    // Redundant explicit truncation: some device/libc paths may ignore O_TRUNC.
    // Never infer that this fixes transfer-client stale tails; the unique file
    // below also avoids overwriting an existing download on the user's PC.
    let _ = file.set_len(0);
    Ok((Some(file), None))
}

/// Initialize once, keeping only rotated run archives under `<dir>/logs/`.
///
/// `path` is the legacy single-file location (`last-run.log`). It is deleted
/// when an archive could be opened, because the archive already holds the very
/// same bytes and writing both doubled the device I/O per flush.
pub fn init(path: impl AsRef<Path>) -> io::Result<()> {
    let _init = INIT.lock().map_err(|_| io::Error::other("diagnostics init lock poisoned"))?;
    if LOG.get().is_some() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "diagnostics already initialized"));
    }
    let path = path.as_ref();
    let (file, archive) = open_destinations(path)?;
    let log = Arc::new(Log::new(file, archive));
    let worker_log = Arc::clone(&log);
    // Spawn before publishing LOG so an unsuccessful spawn leaves init retryable.
    std::thread::Builder::new()
        .name("diagnostic-flush".into())
        .stack_size(64 * 1024)
        .spawn(move || {
        #[cfg(target_os = "vita")]
        unsafe {
            let thid = vitasdk_sys::sceKernelGetThreadId();
            let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
            let _ = vitasdk_sys::sceKernelChangeThreadPriority(thid, 160);
        }
        loop {
            let keep_running = worker_log.wait_for_flush(FLUSH_INTERVAL);
            let _ = worker_log.flush();
            if !keep_running {
                break;
            }
        }
    })?;
    LOG.set(log)
        .map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "diagnostics already initialized"))
}
#[cfg(feature = "skymrp")]
pub fn connect_core() { let _ = skymrp::set_log_sink(record); }
/// Best-effort append, without severity filtering or repeated-warning suppression.
/// Pending buffer updates never perform filesystem I/O so Core 0 / Core 1 callers
/// do not stall behind slow Vita flash storage.
pub fn record(message: &str) {
    if let Some(log) = LOG.get() {
        log.append(message);
    }
}
/// Wake the background flush thread asynchronously without blocking the caller.
/// No-op before [`init`]. Prefer this at UI/session state transitions; keep
/// [`flush`] for exit and error boundaries requiring synchronous OS writes.
pub fn request_flush() {
    if let Some(log) = LOG.get() {
        log.request_flush();
    }
}
/// Write all currently buffered events to both files, returning I/O/lock errors.
/// No-op before init. This is an OS write boundary, NOT a disk durability sync.
/// Call after recording errors and after stopping/joining producers on exit;
/// concurrent records arriving after this call acquires its lock may remain
/// buffered. The process-global log has no automatic shutdown/drop guarantee.
/// The timer retries failed batches; if storage stays unavailable and the buffer
/// fills, subsequent events are dropped (regardless of severity) to bound memory.
pub fn flush() -> io::Result<()> {
    if let Some(log) = LOG.get() {
        log.flush()
    } else {
        Ok(())
    }
}
/// Signal the background flush worker to perform one final flush and exit cleanly.
pub fn shutdown() {
    if let Some(log) = LOG.get() {
        log.request_shutdown();
        let _ = log.flush();
    }
}
/// Call once on the application main thread, before creating the core worker.
/// A Rust panic hook runs before abort; native faults/OOM may bypass it entirely.
pub fn install_panic_log(path: impl AsRef<Path>) {
    let path = path.as_ref().to_path_buf();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(log) = LOG.get() {
            log.try_flush_on_panic();
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let thread = std::thread::current();
            let _ = writeln!(file, "PANIC thread={:?} {info}", thread.name());
            let _ = file.sync_data();
        }
        previous(info);
    }));
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    fn temp_path(label: &str) -> std::path::PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mrp-log-{label}-{}-{sequence}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("last-run.log")
    }
    #[test]
    fn archive_only_mode_removes_legacy_duplicate_log() {
        let path = temp_path("single-destination");
        std::fs::write(&path, b"stale duplicate from an earlier version\n").unwrap();
        let (primary, archive) = open_destinations(&path).unwrap();
        assert!(primary.is_none(), "logs/ archive must be the only destination");
        assert!(archive.is_some());
        assert!(!path.exists(), "legacy last-run.log must be removed, not rewritten");
        // Exactly one file under logs/, carrying the identifying first line.
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap().join("logs"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1);
        assert!(std::fs::read_to_string(&entries[0]).unwrap().starts_with("Run archive: "));
        drop(archive);
    }
    #[test]
    fn archives_are_distinct_and_keep_latest_5() {
        let path = temp_path("archives");
        for i in 0..10 {
            let mut a = new_archive(&path).unwrap();
            let _ = writeln!(a, "run-content-{i}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let data: Vec<_> = std::fs::read_dir(path.parent().unwrap().join("logs")).unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        assert_eq!(data.len(), 5);
        assert!(data.iter().any(|s| s.contains("run-content-9")));
        assert!(data.iter().any(|s| s.contains("run-content-8")));
        assert!(!data.iter().any(|s| s.contains("run-content-0")));
    }
    #[test]
    fn bounded_log_batches_escapes_and_matches_archive_at_limit() {
        let path = temp_path("bounded");
        let log = Log::new(Some(File::create(&path).unwrap()), new_archive(&path));
        log.append("state error: bad package\nsecond line\r\0");
        assert!(std::fs::read_to_string(&path).unwrap().is_empty());
        log.flush().unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("bad package\\nsecond line\\r\\0"));
        assert_eq!(content.lines().count(), 1);
        // Large Unicode lines exercise the byte bound rather than just chars.
        let large = "🦀".repeat(LINE_LIMIT + 100);
        let mut saw_threshold_without_sync_io = false;
        for _ in 0..100 {
            log.append(&large);
            let needs_flush = {
                let p = log.pending.lock().unwrap();
                assert!(p.pending.len() <= MAX_PENDING_BUFFER);
                assert_eq!(p.pending.capacity(), MAX_PENDING_BUFFER);
                if p.pending.len() >= BUFFER_LIMIT {
                    assert!(p.flush_requested);
                    true
                } else {
                    false
                }
            };
            if needs_flush {
                if !saw_threshold_without_sync_io {
                    // Crossing BUFFER_LIMIT must wake the worker rather than writing synchronously.
                    assert_eq!(std::fs::metadata(&path).unwrap().len(), content.len() as u64);
                    saw_threshold_without_sync_io = true;
                }
                log.flush().unwrap();
            }
        }
        assert!(saw_threshold_without_sync_io);
        assert!(std::fs::metadata(&path).unwrap().len() > content.len() as u64);
        assert!(log.pending.lock().unwrap().capped);
        log.append("must not appear");
        log.flush().unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.matches("log limit reached").count(), 1);
        assert!(!content.contains("must not appear"));
        assert!(content.len() as u64 <= LIMIT + LIMIT_MARKER.len() as u64);
        let archive_path = std::fs::read_dir(path.parent().unwrap().join("logs")).unwrap()
            .next().unwrap().unwrap().path();
        let archive = std::fs::read_to_string(archive_path).unwrap();
        assert_eq!(archive.split_once('\n').unwrap().1, content);
    }
    #[test]
    fn archive_failure_is_reported_and_primary_is_not_duplicated_on_retry() {
        let path = temp_path("archive-error");
        let archive_path = path.with_file_name("archive.log");
        std::fs::write(&archive_path, b"").unwrap();
        let log = Log::new(Some(File::create(&path).unwrap()), Some(File::open(&archive_path).unwrap()));
        log.append("error before archive retry");
        assert!(log.flush().is_err());
        {
            let sink = log.io.lock().unwrap();
            assert_eq!(sink.file_written, sink.inflight.len());
            assert_eq!(sink.archive_written, 0);
        }
        log.append("error after archive retry");
        log.io.lock().unwrap().archive = Some(OpenOptions::new().write(true).open(&archive_path).unwrap());
        log.flush().unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.matches("error before archive retry").count(), 1);
        assert_eq!(content.matches("error after archive retry").count(), 1);
        assert_eq!(std::fs::read_to_string(&archive_path).unwrap(), content);
    }
    #[test]
    fn flush_reports_io_errors_and_retries_without_duplicate_archive_bytes() {
        let path = temp_path("io-error");
        std::fs::write(&path, b"").unwrap();
        // Read-only File provides a portable deterministic write failure.
        let log = Log::new(Some(File::open(&path).unwrap()), new_archive(&path));
        log.append("new error must survive retry");
        assert!(log.flush().is_err());
        {
            let sink = log.io.lock().unwrap();
            assert_eq!(sink.file_written, 0);
            assert_eq!(sink.archive_written, sink.inflight.len());
        }
        let large = "x".repeat(LINE_LIMIT);
        for _ in 0..100 {
            log.append(&large);
            assert!(log.pending.lock().unwrap().pending.len() <= MAX_PENDING_BUFFER);
        }
        assert!(log.pending.lock().unwrap().flush_requested);
        log.io.lock().unwrap().file = Some(OpenOptions::new().write(true).open(&path).unwrap());
        log.flush().unwrap();
        assert!(log.pending.lock().unwrap().pending.is_empty());
        assert!(log.io.lock().unwrap().inflight.is_empty());
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.matches("new error must survive retry").count(), 1);
        let archive_path = std::fs::read_dir(path.parent().unwrap().join("logs")).unwrap()
            .next().unwrap().unwrap().path();
        let archive = std::fs::read_to_string(archive_path).unwrap();
        assert_eq!(archive.split_once('\n').unwrap().1, content);
    }
    #[test]
    fn request_flush_and_buffer_threshold_wake_worker_immediately() {
        // Safe no-op before global init.
        request_flush();

        let path = temp_path("wake-worker");
        let log = Arc::new(Log::new(Some(File::create(&path).unwrap()), new_archive(&path)));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_log = Arc::clone(&log);
        let worker_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                if !worker_log.wait_for_flush(FLUSH_INTERVAL) {
                    break;
                }
                let _ = worker_log.flush();
            }
        });

        // Give the worker a moment to enter wait_timeout_while(FLUSH_INTERVAL = 1s).
        std::thread::sleep(Duration::from_millis(20));

        log.append("phase transition wake");
        let started = Instant::now();
        log.request_flush();
        let deadline = started + Duration::from_millis(500);
        loop {
            if std::fs::read_to_string(&path).unwrap().contains("phase transition wake") {
                break;
            }
            assert!(Instant::now() < deadline, "request_flush did not wake worker promptly");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(started.elapsed() < Duration::from_millis(500));

        // Crossing BUFFER_LIMIT via append() must also wake the worker immediately.
        // 8 lines (~16.4 KiB) exceed BUFFER_LIMIT (16 KiB); once those flush, later
        // lines (< BUFFER_LIMIT) legitimately wait for FLUSH_INTERVAL or request_flush.
        let chunk = "b".repeat(LINE_LIMIT);
        let started = Instant::now();
        for i in 0..10 {
            log.append(&format!("burst-{i}-{chunk}"));
        }
        let deadline = started + Duration::from_millis(500);
        loop {
            let text = std::fs::read_to_string(&path).unwrap();
            if text.contains("burst-7-") {
                break;
            }
            assert!(Instant::now() < deadline, "BUFFER_LIMIT threshold did not wake worker promptly");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(started.elapsed() < Duration::from_millis(500));

        stop.store(true, Ordering::Release);
        log.request_flush();
        handle.join().unwrap();
    }
    #[test]
    fn append_never_blocks_on_io_lock_and_drops_overflow_cleanly() {
        let path = temp_path("non-blocking-append");
        let log = Arc::new(Log::new(Some(File::create(&path).unwrap()), None));
        let io_guard = log.io.lock().unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let producer_log = Arc::clone(&log);
        let producer = std::thread::spawn(move || {
            let line = "z".repeat(LINE_LIMIT);
            for i in 0..64 {
                producer_log.append(&format!("entry-{i}-{line}"));
            }
            producer_log.request_flush();
            let _ = tx.send(());
        });

        // Must complete promptly even while the I/O lock is held (simulating slow ux0: write).
        rx.recv_timeout(Duration::from_millis(500))
            .expect("append() or request_flush() blocked on io lock");
        producer.join().unwrap();

        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        {
            let p = log.pending.lock().unwrap();
            assert!(p.pending.len() >= BUFFER_LIMIT);
            assert!(p.pending.len() <= MAX_PENDING_BUFFER);
            assert_eq!(p.pending.capacity(), MAX_PENDING_BUFFER);
            assert!(p.flush_requested);
            // Overflow drop bounds memory without tripping the 512 KiB file cap.
            assert!(!p.capped);
        }

        drop(io_guard);
        log.flush().unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("entry-0-"));
        assert!(!written.contains("entry-63-"), "excess events beyond MAX_PENDING_BUFFER should drop");
        assert!(log.pending.lock().unwrap().pending.is_empty());

        // Subsequent records still append cleanly once storage catches up.
        log.append("post-recovery event");
        log.flush().unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("post-recovery event"));
    }
}
