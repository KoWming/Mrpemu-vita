//! v1 UI protocol. Commands request work; only worker acknowledgements complete it.
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};

pub const API_VERSION: u32 = 1;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Game {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub metadata: Option<GameMetadata>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameMetadata {
    pub app_id: Option<u32>,
    /// Raw MRP application version, not a semantic version or billing-channel version.
    pub version: Option<u32>,
    pub vendor: String,
    pub description: String,
    /// Actual package basename, not the possibly stale embedded filename.
    pub file_name: String,
    /// Actual filesystem size, never the untrusted declared package size.
    pub file_size: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase { Idle, Loading, Running, Paused, Stopping, Error }
fn is_zero(v: &u32) -> bool { *v == 0 }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub phase: Phase,
    pub game_id: Option<String>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub catalog_version: u32,
}
impl Default for State {
    fn default() -> Self { Self { phase: Phase::Idle, game_id: None, error: None, catalog_version: 0 } }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Command {
    Start { #[serde(rename = "gameId")] game_id: String }, Pause {}, Resume {}, Stop {},
}
#[derive(Clone, Debug)]
pub struct Request { pub generation: u64, pub command: Command }
#[derive(Clone, Debug)]
pub enum Completion { Started, Paused, Resumed, Stopped, Failed(String) }

pub struct Controller {
    games: Vec<Game>, state: State, queue: VecDeque<Request>,
    generation: u64, pending: Option<Command>,
}
impl Controller {
    pub fn new(games: Vec<Game>) -> Result<Self, String> {
        let mut ids = HashSet::with_capacity(games.len());
        for game in &games {
            if game.id.is_empty() || !ids.insert(game.id.as_str()) { return Err("empty or duplicate game id".into()); }
        }
        Ok(Self { games, state: State::default(), queue: VecDeque::new(), generation: 0, pending: None })
    }
    pub fn update_games(&mut self, games: Vec<Game>) -> Result<(), String> {
        let mut ids = HashSet::with_capacity(games.len());
        for game in &games {
            if game.id.is_empty() || !ids.insert(game.id.as_str()) { return Err("empty or duplicate game id".into()); }
        }
        self.games = games;
        self.state.catalog_version = self.state.catalog_version.wrapping_add(1);
        Ok(())
    }
    pub fn games(&self) -> &[Game] { &self.games }
    pub fn state(&self) -> &State { &self.state }
    pub fn has_pending(&self) -> bool { self.pending.is_some() }
    pub fn submit(&mut self, command: Command) -> Result<State, String> {
        if self.pending.is_some() && !matches!(command, Command::Stop {}) { return Err("a command is pending".into()); }
        match &command {
            Command::Start { game_id } => {
                if !matches!(self.state.phase, Phase::Idle | Phase::Error) { return Err("stop the current session first".into()); }
                if !self.games.iter().any(|g| &g.id == game_id) { return Err("unknown game id".into()); }
                self.state = State { phase: Phase::Loading, game_id: Some(game_id.clone()), error: None, catalog_version: self.state.catalog_version };
            }
            Command::Pause {} if self.state.phase == Phase::Running => {}
            Command::Resume {} if self.state.phase == Phase::Paused => {}
            Command::Stop {} if !matches!(self.state.phase, Phase::Idle | Phase::Stopping) => {
                self.state.phase = Phase::Stopping;
                self.state.error = None;
            }
            _ => return Err("command is invalid in this state".into()),
        }
        // Stop supersedes queued work; generation rejects late worker replies.
        self.generation += 1;
        self.queue.clear();
        self.queue.push_back(Request { generation: self.generation, command: command.clone() });
        self.pending = Some(command);
        Ok(self.state.clone())
    }
    pub fn take_request(&mut self) -> Option<Request> { self.queue.pop_front() }
    pub fn generation(&self) -> u64 { self.generation }
    /// Terminal completion after joining the worker also clears pending work.
    pub fn finish(&mut self, generation: u64, error: Option<String>) -> bool {
        if generation != self.generation { return false; }
        self.queue.clear();
        self.pending = None;
        let version = self.state.catalog_version;
        if let Some(error) = error {
            self.state.phase = Phase::Error;
            self.state.error = Some(error);
        } else {
            self.state = State { phase: Phase::Idle, game_id: None, error: None, catalog_version: version };
        }
        true
    }
    pub fn complete(&mut self, generation: u64, result: Completion) -> bool {
        if generation != self.generation { return false; }
        let version = self.state.catalog_version;
        let phase = match (&self.pending, result) {
            (Some(Command::Start { .. }), Completion::Started) => Phase::Running,
            (Some(Command::Pause {}), Completion::Paused) => Phase::Paused,
            (Some(Command::Resume {}), Completion::Resumed) => Phase::Running,
            (Some(Command::Stop {}), Completion::Stopped) => {
                self.state = State { phase: Phase::Idle, game_id: None, error: None, catalog_version: version };
                Phase::Idle
            }
            (_, Completion::Failed(message)) if !message.is_empty() => {
                self.state.error = Some(message); Phase::Error
            }
            _ => return false,
        };
        self.state.phase = phase;
        self.pending = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn controller() -> Controller { Controller::new(vec![Game { id: "test".into(), title: "测试".into(), metadata: None }]).unwrap() }
    #[test] fn command_is_not_completion() {
        let mut c = controller();
        assert_eq!(c.submit(Command::Start { game_id: "test".into() }).unwrap().phase, Phase::Loading);
        let r = c.take_request().unwrap();
        assert!(c.complete(r.generation, Completion::Started));
        assert_eq!(c.submit(Command::Pause {}).unwrap().phase, Phase::Running);
        let r = c.take_request().unwrap();
        assert!(c.complete(r.generation, Completion::Paused));
        assert_eq!(c.state().phase, Phase::Paused);
    }
    #[test] fn stop_rejects_stale_start_reply() {
        let mut c = controller();
        c.submit(Command::Start { game_id: "test".into() }).unwrap();
        let old = c.take_request().unwrap();
        c.submit(Command::Stop {}).unwrap();
        assert!(!c.complete(old.generation, Completion::Started));
        let r = c.take_request().unwrap();
        assert!(c.complete(r.generation, Completion::Stopped));
        assert_eq!(c.state(), &State::default());
    }
    #[test] fn late_ack_and_terminal_result_cannot_cross_restarted_session() {
        let mut c = controller();
        c.submit(Command::Start { game_id: "test".into() }).unwrap();
        let first = c.take_request().unwrap();
        c.complete(first.generation, Completion::Started);
        c.submit(Command::Pause {}).unwrap();
        let pause = c.take_request().unwrap();
        c.submit(Command::Stop {}).unwrap();
        let stop = c.take_request().unwrap();
        assert!(!c.complete(pause.generation, Completion::Paused));
        assert!(c.finish(stop.generation, None));
        c.submit(Command::Start { game_id: "test".into() }).unwrap();
        let second = c.take_request().unwrap();
        assert!(!c.finish(first.generation, Some("late error".into())));
        assert!(!c.complete(pause.generation, Completion::Paused));
        assert!(c.complete(second.generation, Completion::Started));
        c.submit(Command::Pause {}).unwrap();
        let pause = c.take_request().unwrap();
        assert!(c.finish(pause.generation, None));
        assert_eq!(c.state(), &State::default());
        assert!(!c.has_pending());
    }
    #[test] fn protocol_is_strict_and_path_free() {
        let cmd: Command = serde_json::from_str(r#"{"type":"start","gameId":"test"}"#).unwrap();
        assert!(controller().submit(cmd).is_ok());
        assert!(controller().submit(Command::Start { game_id: "ux0:secret".into() }).is_err());
        assert!(serde_json::from_str::<Command>(r#"{"type":"stop","path":"x"}"#).is_err());
        assert_eq!(serde_json::to_value(State::default()).unwrap(), serde_json::json!({"phase":"idle","gameId":null,"error":null}));
    }
}
