//! Handshake-controlled receiver teardown before worker completion: no race sleeps.
use super::*;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Fixture {
    // Release before SessionManager/Worker drop joins, including assertion unwind.
    release: Option<Sender<()>>,
    session: SessionManager,
    disconnect: Sender<()>,
    disconnected: Receiver<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) { self.release.take(); }
}
impl Fixture {
    fn new(result: Result<skymrp::RunOutcome, String>, paused: bool, frame_failed: bool, panic: bool) -> Self {
        let (events, receiver) = mpsc::sync_channel(1);
        let (disconnect, drop_receiver) = mpsc::channel();
        let (dropped, disconnected) = mpsc::channel();
        let (release, finish) = mpsc::channel();
        let worker = thread::spawn(move || {
            // Timeouts also protect setup panics before Fixture owns the worker.
            let _ = drop_receiver.recv_timeout(TIMEOUT);
            drop(receiver);
            let _ = dropped.send(());
            let _ = finish.recv_timeout(TIMEOUT);
            assert!(!panic, "fixture worker panic");
            result
        });
        // The catalog is unused: the synthetic controller supplies a restart ID.
        let mut session = SessionManager::new(Catalog::scan(env!("CARGO_MANIFEST_DIR")).unwrap());
        session.controller = Controller::new(vec![Game { id: "fixture".into(), title: "fixture".into(), metadata: None }]).unwrap();
        session.controller.submit(Command::Start { game_id: "fixture".into() }).unwrap();
        let request = session.controller.take_request().unwrap();
        session.controller.complete(request.generation, Completion::Started);
        session.worker = Some(Worker::test_fixture(events, worker, true, paused, frame_failed));
        Self { release: Some(release), session, disconnect, disconnected }
    }
    fn disconnect(&self) {
        self.disconnect.send(()).unwrap();
        self.disconnected.recv_timeout(TIMEOUT).expect("receiver was not dropped");
    }
    fn release_and_join(&mut self) {
        self.release.take().unwrap().send(()).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while self.session.has_worker() {
            self.session.tick();
            assert!(Instant::now() < deadline, "worker was not joined");
            thread::yield_now();
        }
    }
    fn assert_stopping(&mut self, failure: Option<&str>) {
        let s = &mut self.session;
        assert_eq!(s.state().phase, Phase::Stopping);
        assert_eq!(s.failure.as_deref(), failure);
        assert_eq!(s.state().error, None);
        assert!(s.has_worker(), "receiver teardown must not detach the worker");
        assert!(s.worker.as_mut().unwrap().try_finish().is_none());
        assert!(s.command(Command::Start { game_id: "fixture".into() }).is_err());
        assert!(s.command(Command::Pause {}).is_err());
        assert!(s.command(Command::Resume {}).is_err());
        s.tick();
        assert_eq!(s.state().phase, Phase::Stopping);
        assert!(s.has_worker());
    }
    fn assert_restart_allowed(&mut self) {
        assert!(!self.session.has_worker());
        assert!(self.session.awaiting.is_none());
        assert!(self.session.failure.is_none());
        assert!(self.session.held_keys.is_empty());
        assert!(self.session.held_pointer.is_none());
        assert_eq!(self.session.command(Command::Start { game_id: "fixture".into() }).unwrap().phase, Phase::Loading);
        assert!(!self.session.has_worker(), "restart remains queued until tick");
    }
}

#[derive(Clone, Copy, Debug)]
enum Action { Key, Pointer, PauseKeys, PausePointer, PauseBoth, PauseEmpty, Resume }
fn dispatch(f: &mut Fixture, action: Action) {
    let s = &mut f.session;
    match action {
        Action::Key => assert_eq!(s.send_input(Event::KeyDown(MrKey::Select)).unwrap_err(), "session ended"),
        Action::Pointer => assert_eq!(s.send_pointer_edge(crate::interaction::PointerEdge::Down { x: 4.0, y: 5.0 }).unwrap_err(), "session ended"),
        Action::PauseKeys | Action::PausePointer | Action::PauseBoth | Action::PauseEmpty => {
            if matches!(action, Action::PauseKeys | Action::PauseBoth) { s.held_keys.push(MrKey::Select); }
            if matches!(action, Action::PausePointer | Action::PauseBoth) { s.held_pointer = Some((4.0, 5.0)); }
            s.command(Command::Pause {}).unwrap();
            s.tick();
        }
        Action::Resume => {
            s.controller.submit(Command::Pause {}).unwrap();
            let pause = s.controller.take_request().unwrap();
            s.controller.complete(pause.generation, Completion::Paused);
            s.command(Command::Resume {}).unwrap();
            s.tick();
        }
    }
}

#[test]
fn disconnected_send_waits_for_join_and_preserves_actual_result() {
    for action in [Action::Key, Action::Pointer, Action::PauseKeys, Action::PausePointer,
        Action::PauseBoth, Action::PauseEmpty, Action::Resume] {
        for error in [None, Some("actual core failure")] {
            let result = error.map_or(Ok(skymrp::RunOutcome::Exited), |e| Err(e.into()));
            // Stale flags deliberately match the requested pause/resume ack.
            let paused = !matches!(action, Action::Resume);
            let mut f = Fixture::new(result, paused, false, false);
            f.disconnect();
            dispatch(&mut f, action);
            f.assert_stopping(None);
            f.release_and_join();
            assert_eq!(f.session.state().phase, if error.is_some() { Phase::Error } else { Phase::Idle }, "{action:?}");
            assert_eq!(f.session.state().error.as_deref(), error, "{action:?}");
            f.assert_restart_allowed();
        }
    }
}

#[test]
fn disconnected_send_retains_worker_panic_and_frame_failure() {
    for (frame_failed, panic, expected) in [
        (false, true, "worker panicked outside core boundary"),
        (true, false, "invalid frame or poisoned frame mailbox"),
    ] {
        let mut f = Fixture::new(Ok(skymrp::RunOutcome::Exited), false, frame_failed, panic);
        f.disconnect();
        dispatch(&mut f, Action::Key);
        f.assert_stopping(None);
        f.release_and_join();
        assert_eq!(f.session.state().phase, Phase::Error);
        assert_eq!(f.session.state().error.as_deref(), Some(expected));
        f.assert_restart_allowed();
    }
}

#[test]
fn full_queue_stays_fatal_after_late_disconnect() {
    for action in [Action::Key, Action::Pointer, Action::PauseKeys, Action::PausePointer, Action::PauseEmpty, Action::Resume] {
        let mut f = Fixture::new(Ok(skymrp::RunOutcome::Stopped), true, false, false);
        f.session.send_input(Event::KeyDown(MrKey::Num1)).unwrap(); // Fill the one-slot queue.
        let full = WorkerSendError::Full.as_str();
        match action {
            Action::Key => assert_eq!(f.session.send_input(Event::KeyUp(MrKey::Num1)).unwrap_err(), full),
            Action::Pointer => assert_eq!(f.session.send_pointer_edge(crate::interaction::PointerEdge::Up { x: 1.0, y: 2.0 }).unwrap_err(), full),
            _ => {
                // PausePointer/Empty must reach their own send site, not KeyUp.
                if !matches!(action, Action::PauseKeys) { f.session.held_keys.clear(); }
                dispatch(&mut f, action);
            }
        }
        f.assert_stopping(Some(full));
        f.disconnect();
        let error = f.session.worker.as_ref().unwrap().send(Event::KeyUp(MrKey::Num1)).unwrap_err();
        assert_eq!(error, WorkerSendError::Disconnected);
        f.session.send_failed(error);
        f.assert_stopping(Some(full));
        f.release_and_join();
        assert_eq!(f.session.state().phase, Phase::Error);
        assert_eq!(f.session.state().error.as_deref(), Some(full));
        f.assert_restart_allowed();
    }
}

#[test]
fn completion_pending_suppresses_stale_start_ack() {
    let mut f = Fixture::new(Ok(skymrp::RunOutcome::Exited), false, false, false);
    f.disconnect();
    f.session.controller = Controller::new(vec![Game { id: "fixture".into(), title: "fixture".into(), metadata: None }]).unwrap();
    f.session.command(Command::Start { game_id: "fixture".into() }).unwrap();
    let start = f.session.controller.take_request().unwrap();
    f.session.awaiting = Some(start.clone());
    assert_eq!(f.session.state().phase, Phase::Loading);
    assert!(f.session.worker.as_ref().unwrap().started());
    let error = f.session.worker.as_ref().unwrap().send(Event::KeyDown(MrKey::Select)).unwrap_err();
    f.session.send_failed(error);
    assert!(f.session.awaiting.is_none());
    assert!(!f.session.controller.complete(start.generation, Completion::Started));
    f.assert_stopping(None);
    f.release_and_join();
    assert_eq!(f.session.state().phase, Phase::Idle);
}

#[test]
fn mousemove_coalesces_on_full_queue_without_stopping_session() {
    let mut f = Fixture::new(Ok(skymrp::RunOutcome::Stopped), true, false, false);
    // Fill the 1-slot queue with a non-droppable event.
    f.session.send_input(Event::KeyDown(MrKey::Num1)).unwrap();
    // Flooding continuous MouseMove must coalesce cleanly without triggering stop/error.
    for x in 1..=20 {
        assert!(f.session.send_input(Event::MouseMove((x as f32, 10.0))).is_ok());
    }
    // Duplicate stationary coordinate also deduplicates cleanly.
    assert!(f.session.send_input(Event::MouseMove((20.0, 10.0))).is_ok());
    assert_eq!(f.session.state().phase, Phase::Running);
    assert!(f.session.state().error.is_none());
    f.disconnect();
    f.release_and_join();
}
