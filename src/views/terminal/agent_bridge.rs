//! Workspace-scoped Agent <-> Agent MCP coordinator.
//! Routes MCP tool calls from any top-level AGY or Codex tab to peer tabs in the same project.

use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gpui::{App, AppContext, Context, Entity, Task, Window};
use serde_json::{Value, json};

use super::{AgyPane, CodexPane, TabContent, TerminalPanelEvent, TerminalView, WorkspaceTab};
use crate::services::agent_bridge::{
    AgentBridge, AgentProvider, AgentStatus, BridgeCommand, BridgeRegistration, BridgeRequest,
    BridgeResponse, MAX_MESSAGE_BYTES, ModelSetup, TurnSnapshot, TurnState, WorkerModel,
};
use crate::services::capabilities::Server;
use crate::services::codex::CodexAccess;

const DISPATCH_QUEUE_TIMEOUT_SECS: u64 = 60;
const PARTIAL_REPLY_PREVIEW_BYTES: usize = 16 * 1024;
const PREVIEW_CHARS: usize = 160;

enum AgentEntity {
    Agy(Entity<AgyPane>),
    Codex(Entity<CodexPane>),
}

struct AgentTab {
    id: u64,
    entity: AgentEntity,
}

impl AgentTab {
    fn from_tab(tab: &WorkspaceTab) -> Option<Self> {
        let entity = match &tab.content {
            TabContent::Agy(pane) => AgentEntity::Agy(pane.clone()),
            TabContent::Codex(pane) => AgentEntity::Codex(pane.clone()),
            _ => return None,
        };
        Some(Self { id: tab.id, entity })
    }

    fn provider(&self) -> AgentProvider {
        match self.entity {
            AgentEntity::Agy(_) => AgentProvider::Agy,
            AgentEntity::Codex(_) => AgentProvider::Codex,
        }
    }

    fn title(&self, cx: &App) -> String {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).title().to_string(),
            AgentEntity::Codex(p) => p.read(cx).title().to_string(),
        }
    }

    fn generation(&self, cx: &App) -> u64 {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_generation(),
            AgentEntity::Codex(p) => p.read(cx).bridge_generation(),
        }
    }

    fn status(&self, cx: &App) -> AgentStatus {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_status(),
            AgentEntity::Codex(p) => p.read(cx).bridge_status(),
        }
    }

    fn model_setup<'a>(&self, cx: &'a App) -> &'a ModelSetup {
        match &self.entity {
            AgentEntity::Agy(p) => &p.read(cx).model_setup,
            AgentEntity::Codex(p) => &p.read(cx).model_setup,
        }
    }

    fn model_error(&self, cx: &App) -> Option<BridgeResponse> {
        let ModelSetup::Failed(reason) = self.model_setup(cx) else {
            return None;
        };
        Some(BridgeResponse::err(format!(
            "Agent #{}: {reason} Check list_agent_models and retry send_message with this agent_id and valid IDs.",
            self.id
        )))
    }

    fn pick(&self, choice: WorkerModel, cx: &mut App) {
        match &self.entity {
            AgentEntity::Agy(p) => p.update(cx, |v, cx| v.bridge_pick(choice, cx)),
            AgentEntity::Codex(p) => p.update(cx, |v, cx| v.bridge_pick(choice, cx)),
        }
    }

    fn describe(&self, cx: &App, include_models: bool) -> Value {
        let (model, effort) = match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_selection(),
            AgentEntity::Codex(p) => p.read(cx).bridge_selection(),
        };
        let mut data = json!({
            "id": self.id,
            "provider": self.provider().as_str(),
            "status": self.status(cx).as_str(),
            "model": model,
            "reasoning_effort": effort,
        });
        if let ModelSetup::Failed(reason) = self.model_setup(cx) {
            data["model_error"] = json!(reason);
        }
        if include_models {
            data["models"] = match &self.entity {
                AgentEntity::Agy(p) => p.read(cx).bridge_models(),
                AgentEntity::Codex(p) => p.read(cx).bridge_models(),
            };
        }
        data
    }

    fn ready_response(&self, cx: &App) -> BridgeResponse {
        if let Some(error) = self.model_error(cx) {
            return error;
        }
        let status = self.status(cx);
        if status == AgentStatus::Offline {
            return BridgeResponse::err(format!("Agent #{} failed to start (offline).", self.id));
        }
        let mut data = self.describe(cx, true);
        data["ready"] = json!(status != AgentStatus::Starting);
        BridgeResponse::ok(data)
    }

    fn active_turn_id(&self, cx: &App) -> Option<u64> {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_active_turn_id(),
            AgentEntity::Codex(p) => p.read(cx).bridge_active_turn_id(),
        }
    }

    fn turn(&self, turn_id: u64, cx: &App) -> Option<TurnSnapshot> {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_turn(turn_id),
            AgentEntity::Codex(p) => p.read(cx).bridge_turn(turn_id),
        }
    }

    fn last_turn(&self, cx: &App) -> Option<TurnSnapshot> {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_last_turn(),
            AgentEntity::Codex(p) => p.read(cx).bridge_last_turn(),
        }
    }

    fn recent_turns(&self, limit: usize, cx: &App) -> Vec<TurnSnapshot> {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_recent_turns(limit),
            AgentEntity::Codex(p) => p.read(cx).bridge_recent_turns(limit),
        }
    }

    fn turn_count(&self, cx: &App) -> usize {
        match &self.entity {
            AgentEntity::Agy(p) => p.read(cx).bridge_turn_count(),
            AgentEntity::Codex(p) => p.read(cx).bridge_turn_count(),
        }
    }

    fn send(&self, message: String, w: &mut Window, cx: &mut App) -> Result<u64, &'static str> {
        match &self.entity {
            AgentEntity::Agy(p) => p.update(cx, |v, cx| v.bridge_send(message, w, cx)),
            AgentEntity::Codex(p) => p.update(cx, |v, cx| v.bridge_send(message, w, cx)),
        }
    }

    fn stop(&self, cx: &mut App) -> bool {
        match &self.entity {
            AgentEntity::Agy(p) => p.update(cx, |v, cx| v.bridge_stop(cx)),
            AgentEntity::Codex(p) => p.update(cx, |v, cx| v.bridge_stop(cx)),
        }
    }
}

enum WaitKind {
    Ready,
    Dispatch {
        message: String,
        wait_for_reply: bool,
    },
    Turn {
        turn_id: Option<u64>,
    },
}

struct PendingWaiter {
    caller_id: u64,
    caller_gen: u64,
    target_id: u64,
    target_gen: u64,
    deadline: Instant,
    kind: WaitKind,
    reply_tx: Option<mpsc::SyncSender<BridgeResponse>>,
    _timer: Option<Task<()>>,
}

impl PendingWaiter {
    fn reply(&mut self, response: BridgeResponse) {
        if let Some(tx) = self.reply_tx.take() {
            let _ = tx.send(response);
        }
    }
}

pub(super) struct AgentCoordinator {
    bridge: Option<Arc<AgentBridge>>,
    tx: async_channel::Sender<BridgeRequest>,
    rx: Option<async_channel::Receiver<BridgeRequest>>,
    _consumer: Option<Task<()>>,
    registrations: HashMap<u64, BridgeRegistration>,
    worker_owners: HashMap<u64, u64>,
    waiters: Vec<PendingWaiter>,
}

impl Default for AgentCoordinator {
    fn default() -> Self {
        let (tx, rx) = async_channel::unbounded();
        Self {
            bridge: None,
            tx,
            rx: Some(rx),
            _consumer: None,
            registrations: HashMap::new(),
            worker_owners: HashMap::new(),
            waiters: Vec::new(),
        }
    }
}

impl TerminalView {
    pub(super) fn worker_owner(&self, id: u64) -> Option<u64> {
        self.agent_bridge.worker_owners.get(&id).copied()
    }

    pub(super) fn has_team(&self, owner: u64) -> bool {
        self.agent_bridge
            .worker_owners
            .values()
            .any(|id| *id == owner)
    }

    pub(super) fn register_agent_bridge(
        &mut self,
        pane_id: u64,
        provider: AgentProvider,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Server> {
        self.ensure_bridge_consumer(w, cx);
        let bridge = match &self.agent_bridge.bridge {
            Some(existing) => Arc::clone(existing),
            None => match AgentBridge::global() {
                Ok(global) => {
                    self.agent_bridge.bridge = Some(Arc::clone(&global));
                    global
                }
                Err(_) => return None,
            },
        };
        let reg = bridge.register(pane_id, provider, self.agent_bridge.tx.clone());
        let server = reg.server();
        self.agent_bridge.registrations.insert(pane_id, reg);
        Some(server)
    }

    fn ensure_bridge_consumer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(rx) = self.agent_bridge.rx.take() else {
            return;
        };
        let handle = w.window_handle();
        self.agent_bridge._consumer = Some(cx.spawn(async move |view, cx| {
            while let Ok(req) = rx.recv().await {
                let alive = handle
                    .update(cx, |_, window, cx| {
                        view.update(cx, |v, cx| {
                            v.handle_bridge_request(req, window, cx);
                        })
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    fn agent_tab(&self, id: u64) -> Option<AgentTab> {
        self.tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(AgentTab::from_tab)
    }

    fn has_pending_dispatch(&self, target_id: u64) -> bool {
        self.agent_bridge
            .waiters
            .iter()
            .any(|w| w.target_id == target_id && matches!(w.kind, WaitKind::Dispatch { .. }))
    }

    fn spawn_deadline_timer(
        &self,
        deadline: Instant,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let wait = deadline.saturating_duration_since(Instant::now());
        let handle = w.window_handle();
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(wait).await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = view.update(cx, |v, cx| v.poll_agent_bridge(window, cx));
            });
        })
    }

    pub(super) fn on_agent_tab_closed(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.agent_bridge.registrations.remove(&id);
        self.agent_bridge.worker_owners.remove(&id);
        self.agent_bridge
            .worker_owners
            .retain(|_, owner| *owner != id);
        self.poll_agent_bridge(w, cx);
    }

    pub(super) fn on_other_tabs_closed(
        &mut self,
        keep_id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_bridge
            .registrations
            .retain(|id, _| *id == keep_id);
        self.agent_bridge
            .worker_owners
            .retain(|_, owner| *owner == keep_id);
        self.poll_agent_bridge(w, cx);
    }

    fn handle_bridge_request(
        &mut self,
        req: BridgeRequest,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(caller) = self.agent_tab(req.caller_id) else {
            let _ = req
                .reply_tx
                .send(BridgeResponse::err("Caller agent tab is closed."));
            return;
        };
        let caller_gen = caller.generation(cx);

        match req.command {
            BridgeCommand::ListAgentModels { provider } => {
                let agents: Vec<Value> = self
                    .tabs
                    .iter()
                    .filter_map(AgentTab::from_tab)
                    .filter(|tab| provider.is_none_or(|p| tab.provider() == p))
                    .map(|tab| tab.describe(cx, true))
                    .collect();
                let _ = req.reply_tx.send(BridgeResponse::ok(json!({
                    "agents": agents,
                    "note": "For a missing provider, call spawn_agent first. AGY reports reasoning_efforts for the selected model only."
                })));
            }
            BridgeCommand::ListAgents => {
                let agents: Vec<Value> = self
                    .tabs
                    .iter()
                    .filter_map(AgentTab::from_tab)
                    .map(|tab| {
                        let last_reply_preview = tab
                            .last_turn(cx)
                            .map(|t| preview_text(&t.reply, PREVIEW_CHARS))
                            .filter(|s| !s.is_empty());
                        let mut entry = tab.describe(cx, false);
                        entry["title"] = json!(tab.title(cx));
                        entry["is_self"] = json!(tab.id == req.caller_id);
                        entry["spawned_by_self"] =
                            json!(self.worker_owner(tab.id) == Some(req.caller_id));
                        entry["turn_count"] = json!(tab.turn_count(cx));
                        if let Some(preview) = last_reply_preview {
                            entry["last_reply_preview"] = json!(preview);
                        }
                        entry
                    })
                    .collect();
                let _ = req.reply_tx.send(BridgeResponse::ok(json!({
                    "self_id": req.caller_id,
                    "self_provider": req.caller_provider.as_str(),
                    "agents": agents,
                })));
            }
            BridgeCommand::SpawnAgent {
                provider,
                access,
                selection,
                wait_ready_secs,
            } => {
                let id = self.spawn_worker_tab(provider, access, req.caller_id, w, cx);
                let Some(target) = self.agent_tab(id) else {
                    let _ = req
                        .reply_tx
                        .send(BridgeResponse::err("Could not create worker tab."));
                    return;
                };
                if let Some(choice) = selection {
                    target.pick(choice, cx);
                }
                if wait_ready_secs == 0 || target.status(cx) != AgentStatus::Starting {
                    let _ = req.reply_tx.send(target.ready_response(cx));
                    return;
                }
                let deadline = Instant::now() + Duration::from_secs(wait_ready_secs);
                let timer = self.spawn_deadline_timer(deadline, w, cx);
                self.agent_bridge.waiters.push(PendingWaiter {
                    caller_id: req.caller_id,
                    caller_gen,
                    target_id: id,
                    target_gen: target.generation(cx),
                    deadline,
                    kind: WaitKind::Ready,
                    reply_tx: Some(req.reply_tx),
                    _timer: Some(timer),
                });
            }
            BridgeCommand::SendMessage {
                agent_id,
                provider,
                access,
                selection,
                message,
                wait,
                timeout_secs,
            } => {
                let (target_id, spawned) = if let Some(id) = agent_id {
                    if id == req.caller_id {
                        let _ = req.reply_tx.send(BridgeResponse::err(
                            "Cannot send a message to yourself. Choose another agent_id or omit agent_id and pass provider.",
                        ));
                        return;
                    }
                    (id, false)
                } else if let Some(provider) = provider {
                    let id = self.spawn_worker_tab(provider, access, req.caller_id, w, cx);
                    (id, true)
                } else {
                    let _ = req
                        .reply_tx
                        .send(BridgeResponse::err("Provide either agent_id or provider."));
                    return;
                };

                let Some(target) = self.agent_tab(target_id) else {
                    let _ = req.reply_tx.send(BridgeResponse::err(format!(
                        "No agent tab with id {target_id} exists in this project."
                    )));
                    return;
                };
                if self.has_pending_dispatch(target_id) {
                    let _ = req.reply_tx.send(BridgeResponse::err(format!(
                        "Agent #{target_id} already has a queued message waiting to start. Call wait_for_agent first."
                    )));
                    return;
                }
                if let Some(choice) = selection {
                    if !spawned
                        && !self
                            .team_sessions(req.caller_id, cx)
                            .any(|t| t.id == target_id)
                    {
                        let _ = req.reply_tx.send(BridgeResponse::err(
                            "Only workers spawned by this conversation can change models.",
                        ));
                        return;
                    }
                    if matches!(target.model_setup(cx), ModelSetup::Pending(_)) {
                        let _ = req.reply_tx.send(BridgeResponse::err(
                            "A model change is already pending. Wait for the worker to be ready.",
                        ));
                        return;
                    }
                    if matches!(target.status(cx), AgentStatus::Idle | AgentStatus::Starting) {
                        target.pick(choice, cx);
                    }
                }
                if let Some(error) = target.model_error(cx) {
                    let _ = req.reply_tx.send(error);
                    return;
                }
                let target_provider = target.provider();
                let target_gen = target.generation(cx);
                match target.status(cx) {
                    AgentStatus::Offline => {
                        let _ = req.reply_tx.send(BridgeResponse::err(format!(
                            "Agent #{target_id} is offline or unavailable in this project."
                        )));
                    }
                    AgentStatus::Working | AgentStatus::NeedsInput => {
                        let _ = req.reply_tx.send(BridgeResponse::err(format!(
                            "Agent #{target_id} is currently {}. Call wait_for_agent or stop_agent first.",
                            target.status(cx).as_str()
                        )));
                    }
                    AgentStatus::Starting => {
                        if wait {
                            let deadline = Instant::now() + Duration::from_secs(timeout_secs);
                            let timer = self.spawn_deadline_timer(deadline, w, cx);
                            self.agent_bridge.waiters.push(PendingWaiter {
                                caller_id: req.caller_id,
                                caller_gen,
                                target_id,
                                target_gen,
                                deadline,
                                kind: WaitKind::Dispatch {
                                    message,
                                    wait_for_reply: true,
                                },
                                reply_tx: Some(req.reply_tx),
                                _timer: Some(timer),
                            });
                        } else {
                            // Fire-and-forget parallel dispatch: queue behind the scenes and return immediately.
                            let deadline =
                                Instant::now() + Duration::from_secs(DISPATCH_QUEUE_TIMEOUT_SECS);
                            let timer = self.spawn_deadline_timer(deadline, w, cx);
                            self.agent_bridge.waiters.push(PendingWaiter {
                                caller_id: req.caller_id,
                                caller_gen,
                                target_id,
                                target_gen,
                                deadline,
                                kind: WaitKind::Dispatch {
                                    message,
                                    wait_for_reply: false,
                                },
                                reply_tx: None,
                                _timer: Some(timer),
                            });
                            let _ = req.reply_tx.send(BridgeResponse::ok(json!({
                                "agent_id": target_id,
                                "provider": target_provider.as_str(),
                                "spawned": spawned,
                                "status": "starting",
                                "queued": true,
                                "note": "Worker is starting and will receive the message automatically. Call wait_for_agent to collect its reply."
                            })));
                        }
                    }
                    AgentStatus::Idle => match target.send(message, w, cx) {
                        Ok(turn_id) => {
                            if !wait {
                                let _ = req.reply_tx.send(BridgeResponse::ok(json!({
                                    "agent_id": target_id,
                                    "provider": target_provider.as_str(),
                                    "spawned": spawned,
                                    "turn_id": turn_id,
                                    "status": "working",
                                })));
                            } else {
                                let deadline = Instant::now() + Duration::from_secs(timeout_secs);
                                let timer = self.spawn_deadline_timer(deadline, w, cx);
                                self.agent_bridge.waiters.push(PendingWaiter {
                                    caller_id: req.caller_id,
                                    caller_gen,
                                    target_id,
                                    target_gen,
                                    deadline,
                                    kind: WaitKind::Turn {
                                        turn_id: Some(turn_id),
                                    },
                                    reply_tx: Some(req.reply_tx),
                                    _timer: Some(timer),
                                });
                            }
                        }
                        Err(err) => {
                            let _ = req.reply_tx.send(BridgeResponse::err(err));
                        }
                    },
                }
            }
            BridgeCommand::WaitForAgent {
                agent_id,
                timeout_secs,
            } => {
                if agent_id == req.caller_id {
                    let _ = req
                        .reply_tx
                        .send(BridgeResponse::err("Cannot wait on yourself."));
                    return;
                }
                let Some(target) = self.agent_tab(agent_id) else {
                    let _ = req.reply_tx.send(BridgeResponse::err(format!(
                        "No agent tab with id {agent_id} exists in this project."
                    )));
                    return;
                };
                let target_provider = target.provider();
                let target_gen = target.generation(cx);
                if let Some(error) = target.model_error(cx) {
                    let _ = req.reply_tx.send(error);
                    return;
                }
                let pending_dispatch = self.has_pending_dispatch(agent_id);

                if !pending_dispatch {
                    match target.status(cx) {
                        AgentStatus::Idle => {
                            let resp = match target.last_turn(cx) {
                                Some(turn) => turn_response(agent_id, target_provider, &turn),
                                None => BridgeResponse::ok(json!({
                                    "agent_id": agent_id,
                                    "provider": target_provider.as_str(),
                                    "status": "idle",
                                    "note": "Agent has not run any turns yet."
                                })),
                            };
                            let _ = req.reply_tx.send(resp);
                            return;
                        }
                        AgentStatus::Offline => {
                            let _ = req.reply_tx.send(BridgeResponse::err(format!(
                                "Agent #{agent_id} is offline."
                            )));
                            return;
                        }
                        AgentStatus::NeedsInput => {
                            let partial = target
                                .last_turn(cx)
                                .map(|t| truncate_text(&t.reply, PARTIAL_REPLY_PREVIEW_BYTES).0)
                                .unwrap_or_default();
                            let _ = req.reply_tx.send(BridgeResponse::ok(json!({
                                "agent_id": agent_id,
                                "provider": target_provider.as_str(),
                                "turn_id": target.active_turn_id(cx),
                                "status": "needs_input",
                                "partial_reply": partial,
                                "message": format!("Agent #{agent_id} is waiting for user approval or input in its tab.")
                            })));
                            return;
                        }
                        AgentStatus::Starting | AgentStatus::Working => {}
                    }
                }

                let deadline = Instant::now() + Duration::from_secs(timeout_secs);
                let timer = self.spawn_deadline_timer(deadline, w, cx);
                self.agent_bridge.waiters.push(PendingWaiter {
                    caller_id: req.caller_id,
                    caller_gen,
                    target_id: agent_id,
                    target_gen,
                    deadline,
                    kind: WaitKind::Turn {
                        turn_id: if pending_dispatch {
                            None
                        } else {
                            target.active_turn_id(cx)
                        },
                    },
                    reply_tx: Some(req.reply_tx),
                    _timer: Some(timer),
                });
            }
            BridgeCommand::ReadAgent {
                agent_id,
                last_turns,
            } => {
                let Some(target) = self.agent_tab(agent_id) else {
                    let _ = req.reply_tx.send(BridgeResponse::err(format!(
                        "No agent tab with id {agent_id} exists in this project."
                    )));
                    return;
                };
                let status = target.status(cx);
                let turns = target.recent_turns(last_turns, cx);
                let per_turn_cap = (MAX_MESSAGE_BYTES / turns.len().max(1)).max(2048);
                let serialized_turns: Vec<Value> = turns
                    .into_iter()
                    .map(|t| {
                        let (prompt, prompt_truncated) = truncate_text(&t.prompt, per_turn_cap / 2);
                        let (reply, reply_truncated) = truncate_text(&t.reply, per_turn_cap);
                        let mut item = json!({
                            "turn_id": t.id,
                            "status": t.status.as_str(),
                            "prompt": prompt,
                            "reply": reply,
                        });
                        if prompt_truncated || reply_truncated {
                            item["truncated"] = json!(true);
                        }
                        if let Some(error) = t.error {
                            item["error"] = json!(error);
                        }
                        item
                    })
                    .collect();
                let _ = req.reply_tx.send(BridgeResponse::ok(json!({
                    "agent_id": agent_id,
                    "provider": target.provider().as_str(),
                    "title": target.title(cx),
                    "status": status.as_str(),
                    "turn_count": target.turn_count(cx),
                    "turns": serialized_turns,
                })));
            }
            BridgeCommand::StopAgent { agent_id, close } => {
                if agent_id == req.caller_id {
                    let _ = req
                        .reply_tx
                        .send(BridgeResponse::err("Cannot stop yourself."));
                    return;
                }
                let Some(target) = self.agent_tab(agent_id) else {
                    let _ = req.reply_tx.send(BridgeResponse::err(format!(
                        "No agent tab with id {agent_id} exists in this project."
                    )));
                    return;
                };
                // Cancel any pending background dispatches targeting this agent.
                self.agent_bridge.waiters.retain(|w| {
                    !(w.target_id == agent_id && matches!(w.kind, WaitKind::Dispatch { .. }))
                });
                let stopped = target.stop(cx);
                let owned_worker =
                    self.agent_bridge.worker_owners.get(&agent_id) == Some(&req.caller_id);
                let mut closed = false;
                let mut note = None;
                if close {
                    if owned_worker {
                        self.remove_tab(agent_id, w, cx);
                        closed = true;
                    } else {
                        note = Some(
                            "Only worker tabs spawned by this agent can be closed automatically.",
                        );
                    }
                }
                let mut data = json!({
                    "agent_id": agent_id,
                    "stopped": stopped,
                    "closed": closed,
                });
                if let Some(note) = note {
                    data["note"] = json!(note);
                }
                let _ = req.reply_tx.send(BridgeResponse::ok(data));
            }
        }
    }

    fn spawn_worker_tab(
        &mut self,
        provider: AgentProvider,
        access: Option<CodexAccess>,
        owner_id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = match provider {
            AgentProvider::Agy => {
                let ws = self.workspace.clone();
                let branch = self.git_branch.clone();
                let pane = cx.new(|cx| AgyPane::new(ws, branch, None, true, w, cx));
                self.attach_agy_tab(None, pane, w, cx)
            }
            AgentProvider::Codex => {
                let ws = self.workspace.clone();
                let branch = self.git_branch.clone();
                let worker_access = access.unwrap_or(CodexAccess::WorkspaceWrite);
                let pane =
                    cx.new(|cx| CodexPane::new(ws, branch, None, Some(worker_access), w, cx));
                self.attach_codex_tab(None, pane, w, cx)
            }
        };
        self.agent_bridge.worker_owners.insert(id, owner_id);
        self.bind_worker_view(id, owner_id, cx);
        cx.emit(TerminalPanelEvent::LayoutChanged);
        cx.notify();
        id
    }

    pub(super) fn poll_agent_bridge(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.agent_bridge.waiters.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut all = std::mem::take(&mut self.agent_bridge.waiters);
        // Process Dispatch waiters before Turn waiters so a Turn waiter sees newly dispatched turns immediately.
        let mut dispatches = Vec::new();
        let mut others = Vec::new();
        for waiter in all.drain(..) {
            if matches!(waiter.kind, WaitKind::Dispatch { .. }) {
                dispatches.push(waiter);
            } else {
                others.push(waiter);
            }
        }

        let mut remaining = Vec::new();
        let mut newly_started_turns: HashMap<u64, u64> = HashMap::new();

        for mut waiter in dispatches {
            if !self.caller_valid(waiter.caller_id, waiter.caller_gen, cx) {
                waiter.reply(BridgeResponse::err("Caller chat closed or reset."));
                continue;
            }
            let Some(target) = self.agent_tab(waiter.target_id) else {
                waiter.reply(BridgeResponse::err("Target agent tab closed."));
                continue;
            };
            if target.generation(cx) != waiter.target_gen {
                waiter.reply(BridgeResponse::err("Target agent conversation changed."));
                continue;
            }
            if let Some(error) = target.model_error(cx) {
                waiter.reply(error);
                continue;
            }
            match target.status(cx) {
                AgentStatus::Idle => {
                    let WaitKind::Dispatch {
                        message,
                        wait_for_reply,
                    } = std::mem::replace(&mut waiter.kind, WaitKind::Ready)
                    else {
                        continue;
                    };
                    match target.send(message, w, cx) {
                        Ok(turn_id) => {
                            newly_started_turns.insert(waiter.target_id, turn_id);
                            if wait_for_reply {
                                waiter.kind = WaitKind::Turn {
                                    turn_id: Some(turn_id),
                                };
                                others.push(waiter);
                            } else {
                                waiter.reply(BridgeResponse::ok(json!({
                                    "agent_id": waiter.target_id,
                                    "provider": target.provider().as_str(),
                                    "turn_id": turn_id,
                                    "status": "working",
                                })));
                            }
                        }
                        Err(err) => waiter.reply(BridgeResponse::err(err)),
                    }
                }
                AgentStatus::Offline => {
                    waiter.reply(BridgeResponse::err(
                        "Target agent went offline before the message could be sent.",
                    ));
                }
                AgentStatus::Working | AgentStatus::NeedsInput => {
                    waiter.reply(BridgeResponse::err(
                        "Target agent became busy before the message could be sent.",
                    ));
                }
                AgentStatus::Starting => {
                    if now >= waiter.deadline {
                        waiter.reply(BridgeResponse::err(
                            "Timed out waiting for target agent to start.",
                        ));
                    } else {
                        remaining.push(waiter);
                    }
                }
            }
        }

        for mut waiter in others {
            if !self.caller_valid(waiter.caller_id, waiter.caller_gen, cx) {
                waiter.reply(BridgeResponse::err("Caller chat closed or reset."));
                continue;
            }
            let Some(target) = self.agent_tab(waiter.target_id) else {
                waiter.reply(BridgeResponse::err("Target agent tab closed."));
                continue;
            };
            if target.generation(cx) != waiter.target_gen {
                waiter.reply(BridgeResponse::err("Target agent conversation changed."));
                continue;
            }
            let provider = target.provider();
            let status = target.status(cx);
            if let Some(error) = target.model_error(cx) {
                waiter.reply(error);
                continue;
            }

            match &mut waiter.kind {
                WaitKind::Ready => match status {
                    AgentStatus::Starting if now < waiter.deadline => remaining.push(waiter),
                    _ => waiter.reply(target.ready_response(cx)),
                },
                WaitKind::Turn { turn_id } => {
                    if turn_id.is_none() {
                        if let Some(&started) = newly_started_turns.get(&waiter.target_id) {
                            *turn_id = Some(started);
                        } else if remaining.iter().any(|w| {
                            w.target_id == waiter.target_id
                                && matches!(w.kind, WaitKind::Dispatch { .. })
                        }) {
                            if now >= waiter.deadline {
                                waiter.reply(BridgeResponse::ok(json!({
                                    "agent_id": waiter.target_id,
                                    "provider": provider.as_str(),
                                    "status": "starting",
                                    "note": "Worker is still starting and queued to run. Call wait_for_agent again."
                                })));
                            } else {
                                remaining.push(waiter);
                            }
                            continue;
                        } else if let Some(active) = target.active_turn_id(cx) {
                            *turn_id = Some(active);
                        } else if status == AgentStatus::Idle {
                            let resp = match target.last_turn(cx) {
                                Some(turn) => turn_response(waiter.target_id, provider, &turn),
                                None => BridgeResponse::ok(json!({
                                    "agent_id": waiter.target_id,
                                    "provider": provider.as_str(),
                                    "status": "idle",
                                    "note": "Agent has not run any turns yet."
                                })),
                            };
                            waiter.reply(resp);
                            continue;
                        } else if status == AgentStatus::Offline {
                            waiter.reply(BridgeResponse::err("Target agent went offline."));
                            continue;
                        } else if now >= waiter.deadline {
                            waiter.reply(BridgeResponse::ok(json!({
                                "agent_id": waiter.target_id,
                                "provider": provider.as_str(),
                                "status": status.as_str(),
                                "note": "Still starting. Call wait_for_agent again."
                            })));
                            continue;
                        } else {
                            remaining.push(waiter);
                            continue;
                        }
                    }

                    let Some(tid) = *turn_id else {
                        remaining.push(waiter);
                        continue;
                    };
                    if let Some(snap) = target.turn(tid, cx) {
                        if snap.status.is_terminal() {
                            waiter.reply(turn_response(waiter.target_id, provider, &snap));
                            continue;
                        }
                        if snap.status == TurnState::NeedsInput || status == AgentStatus::NeedsInput
                        {
                            let (partial, _) =
                                truncate_text(&snap.reply, PARTIAL_REPLY_PREVIEW_BYTES);
                            waiter.reply(BridgeResponse::ok(json!({
                                "agent_id": waiter.target_id,
                                "provider": provider.as_str(),
                                "turn_id": tid,
                                "status": "needs_input",
                                "partial_reply": partial,
                                "message": format!("Agent #{} is waiting for user approval or input in its tab.", waiter.target_id)
                            })));
                            continue;
                        }
                        if status == AgentStatus::Offline {
                            waiter.reply(BridgeResponse::err(
                                "Target agent went offline before finishing.",
                            ));
                            continue;
                        }
                        if now >= waiter.deadline {
                            let (partial, _) =
                                truncate_text(&snap.reply, PARTIAL_REPLY_PREVIEW_BYTES);
                            waiter.reply(BridgeResponse::ok(json!({
                                "agent_id": waiter.target_id,
                                "provider": provider.as_str(),
                                "turn_id": tid,
                                "status": "working",
                                "partial_reply": partial,
                                "note": "Still working. Call wait_for_agent to keep waiting, read_agent to inspect progress, or stop_agent to interrupt."
                            })));
                            continue;
                        }
                        remaining.push(waiter);
                    } else if status == AgentStatus::Offline {
                        waiter.reply(BridgeResponse::err("Target agent went offline."));
                    } else if now >= waiter.deadline {
                        waiter.reply(BridgeResponse::ok(json!({
                            "agent_id": waiter.target_id,
                            "provider": provider.as_str(),
                            "turn_id": tid,
                            "status": status.as_str(),
                        })));
                    } else {
                        remaining.push(waiter);
                    }
                }
                WaitKind::Dispatch { .. } => {}
            }
        }

        self.agent_bridge.waiters.extend(remaining);
    }

    fn caller_valid(&self, caller_id: u64, expected_gen: u64, cx: &App) -> bool {
        self.agent_tab(caller_id)
            .is_some_and(|tab| tab.generation(cx) == expected_gen)
    }

    #[cfg(test)]
    fn attach_test_bridge(
        &mut self,
        bridge: Arc<AgentBridge>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_bridge.bridge = Some(bridge);
        self.ensure_bridge_consumer(w, cx);
    }
}

fn turn_response(agent_id: u64, provider: AgentProvider, turn: &TurnSnapshot) -> BridgeResponse {
    let (reply, truncated) = truncate_text(&turn.reply, MAX_MESSAGE_BYTES);
    let mut data = json!({
        "agent_id": agent_id,
        "provider": provider.as_str(),
        "turn_id": turn.id,
        "status": turn.status.as_str(),
        "reply": reply,
    });
    if truncated {
        data["truncated"] = json!(true);
    }
    if let Some(error) = &turn.error {
        data["error"] = json!(error);
    }
    BridgeResponse::ok(data)
}

fn truncate_text(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}\n…[truncated]", &text[..end]), true)
}

fn preview_text(text: &str, max_chars: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = normalized.chars().take(max_chars).collect();
    if normalized.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::agy::{AgyEvent, AgyWorker, protocol::SessionUpdate};
    use crate::services::codex::{
        CodexApprovalKind, CodexApprovalRequest, CodexEvent, CodexTurnStatus, CodexWorker,
    };
    use gpui::{TestAppContext, prelude::*};
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::thread;

    fn mcp_call(url: &str, tool: &str, arguments: Value) -> (bool, Value) {
        let parsed = url::Url::parse(url).unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", parsed.port().unwrap())
            .parse()
            .unwrap();
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
            }
        }))
        .unwrap();
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            parsed.path(),
            addr.port(),
            payload.len()
        );
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (_, body) = raw.split_once("\r\n\r\n").unwrap();
        let rpc: Value = serde_json::from_str(body).unwrap();
        let is_error = rpc["result"]["isError"].as_bool().unwrap_or(false);
        let text = rpc["result"]["content"][0]["text"].as_str().unwrap();
        (is_error, serde_json::from_str(text).unwrap())
    }

    fn pump_call(
        vcx: &mut gpui::VisualTestContext,
        handle: thread::JoinHandle<(bool, Value)>,
    ) -> (bool, Value) {
        for _ in 0..500 {
            vcx.run_until_parked();
            if handle.is_finished() {
                return handle.join().unwrap();
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for MCP call to finish");
    }

    fn pump_until(
        vcx: &mut gpui::VisualTestContext,
        mut ready: impl FnMut(&mut gpui::VisualTestContext) -> bool,
    ) {
        for _ in 0..500 {
            vcx.run_until_parked();
            if ready(vcx) {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for condition");
    }

    #[gpui::test]
    async fn master_converses_multi_turn_async_and_guards_peer_lifecycle(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let bridge = AgentBridge::start().unwrap();
        let (agy_worker, agy_prompt) = AgyWorker::capture_prompts();
        let (codex_worker, codex_prompt) = CodexWorker::capture_prompts();
        let mut handles = None;
        let mut panel_handle = None;

        let (_, vcx) = cx.add_window_view(|w, cx| {
            let agy = cx.new(|cx| AgyPane::for_bridge_test(agy_worker, w, cx));
            let codex = cx.new(|cx| CodexPane::for_bridge_test(codex_worker, w, cx));
            let panel = cx.new(|cx| {
                let mut panel = TerminalView::new("test-project".into(), cx);
                panel.attach_test_bridge(Arc::clone(&bridge), w, cx);
                let agy_id = panel.attach_agy_tab(None, agy.clone(), w, cx);
                let reg =
                    bridge.register(agy_id, AgentProvider::Agy, panel.agent_bridge.tx.clone());
                let url = reg.url().to_owned();
                panel.agent_bridge.registrations.insert(agy_id, reg);
                let codex_id = panel.attach_codex_tab(None, codex.clone(), w, cx);
                let codex_reg = bridge.register(
                    codex_id,
                    AgentProvider::Codex,
                    panel.agent_bridge.tx.clone(),
                );
                let codex_url = codex_reg.url().to_owned();
                panel.agent_bridge.registrations.insert(codex_id, codex_reg);
                handles = Some((agy.clone(), codex.clone(), agy_id, codex_id, url, codex_url));
                panel
            });
            panel_handle = Some(panel.clone());
            gpui_component::Root::new(panel, w, cx)
        });

        let panel = panel_handle.unwrap();
        let (agy, codex, agy_id, codex_id, agy_url, codex_url) = handles.unwrap();

        // 1. list_agents sees both AGY (self) and Codex (peer).
        let url1 = agy_url.clone();
        let list_call = thread::spawn(move || mcp_call(&url1, "list_agents", json!({})));
        let (is_err, listed) = pump_call(vcx, list_call);
        assert!(!is_err);
        assert_eq!(listed["self_id"], agy_id);
        assert_eq!(listed["agents"].as_array().unwrap().len(), 2);

        let url = agy_url.clone();
        let override_peer = thread::spawn(move || {
            mcp_call(
                &url,
                "send_message",
                json!({ "agent_id": codex_id, "model": "test", "message": "Review" }),
            )
        });
        let (is_err, denied) = pump_call(vcx, override_peer);
        assert!(is_err);
        assert!(denied["error"].as_str().unwrap().contains("spawned"));
        assert!(codex_prompt().is_none());

        // 2. Synchronous multi-turn back-and-forth: AGY -> Codex -> AGY -> Codex.
        let url2 = agy_url.clone();
        let ask1 = thread::spawn(move || {
            mcp_call(
                &url2,
                "send_message",
                json!({ "agent_id": codex_id, "message": "Review parser.rs", "wait": true }),
            )
        });
        pump_until(vcx, |_| {
            codex_prompt().as_deref() == Some("Review parser.rs")
        });
        vcx.update_window_entity(&codex, |v, w, cx| {
            v.on_event(
                CodexEvent::MessageComplete("Found off-by-one bug".into()),
                w,
                cx,
            );
            v.on_event(CodexEvent::TurnFinished(CodexTurnStatus::Completed), w, cx);
        });
        let (is_err, reply1) = pump_call(vcx, ask1);
        assert!(!is_err);
        assert_eq!(reply1["status"], "completed");
        assert_eq!(reply1["reply"], "Found off-by-one bug");

        // Second turn in the same Codex conversation.
        let url3 = agy_url.clone();
        let ask2 = thread::spawn(move || {
            mcp_call(
                &url3,
                "send_message",
                json!({ "agent_id": codex_id, "message": "Fix it and confirm", "wait": true }),
            )
        });
        pump_until(vcx, |_| {
            codex_prompt().as_deref() == Some("Fix it and confirm")
        });
        vcx.update_window_entity(&codex, |v, w, cx| {
            v.on_event(
                CodexEvent::MessageComplete("Fixed and verified".into()),
                w,
                cx,
            );
            v.on_event(CodexEvent::TurnFinished(CodexTurnStatus::Completed), w, cx);
        });
        let (is_err, reply2) = pump_call(vcx, ask2);
        assert!(!is_err);
        assert_eq!(reply2["reply"], "Fixed and verified");

        // 3. read_agent returns both turns cleanly.
        let url4 = agy_url.clone();
        let read_call = thread::spawn(move || {
            mcp_call(
                &url4,
                "read_agent",
                json!({ "agent_id": codex_id, "last_turns": 5 }),
            )
        });
        let (is_err, history) = pump_call(vcx, read_call);
        assert!(!is_err);
        assert_eq!(history["turn_count"], 2);
        assert_eq!(history["turns"].as_array().unwrap().len(), 2);

        // 4. Async dispatch (wait=false) + wait_for_agent waking on needs_input + stop_agent.
        let url5 = agy_url.clone();
        let async_send = thread::spawn(move || {
            mcp_call(
                &url5,
                "send_message",
                json!({ "agent_id": codex_id, "message": "Run full suite", "wait": false }),
            )
        });
        let (is_err, started) = pump_call(vcx, async_send);
        assert!(!is_err);
        assert_eq!(started["status"], "working");
        assert_eq!(codex_prompt().as_deref(), Some("Run full suite"));

        let url6 = agy_url.clone();
        let waiter = thread::spawn(move || {
            mcp_call(&url6, "wait_for_agent", json!({ "agent_id": codex_id }))
        });
        pump_until(vcx, |vcx| {
            vcx.update(|_, cx| !panel.read(cx).agent_bridge.waiters.is_empty())
        });
        vcx.update_window_entity(&codex, |v, w, cx| {
            v.on_event(
                CodexEvent::ApprovalRequested(CodexApprovalRequest {
                    request_id: json!(9),
                    item_id: "cmd-1".into(),
                    title: "Run cargo test".into(),
                    reason: None,
                    kind: CodexApprovalKind::LegacyCommand {
                        command: "cargo test".into(),
                        cwd: "test-project".into(),
                    },
                }),
                w,
                cx,
            );
        });
        let (is_err, attention) = pump_call(vcx, waiter);
        assert!(!is_err);
        assert_eq!(attention["status"], "needs_input");

        // 5. stop_agent(close=true) interrupts a non-worker tab but refuses to close a user's tab.
        let url7 = agy_url.clone();
        let stop_call = thread::spawn(move || {
            mcp_call(
                &url7,
                "stop_agent",
                json!({ "agent_id": codex_id, "close": true }),
            )
        });
        let (is_err, stop_res) = pump_call(vcx, stop_call);
        assert!(!is_err);
        assert_eq!(stop_res["stopped"], true);
        assert_eq!(stop_res["closed"], false);

        // 6. Self-messaging is rejected, and reverse direction (Codex -> AGY) also works.
        let url8 = agy_url.clone();
        let self_send = thread::spawn(move || {
            mcp_call(
                &url8,
                "send_message",
                json!({ "agent_id": agy_id, "message": "loop" }),
            )
        });
        let (is_err, _) = pump_call(vcx, self_send);
        assert!(is_err);

        // Codex -> AGY synchronous conversation.
        let url9 = codex_url.clone();
        let reverse_call = thread::spawn(move || {
            mcp_call(
                &url9,
                "send_message",
                json!({ "agent_id": agy_id, "message": "Verify layout", "wait": true }),
            )
        });
        let mut received_agy = None;
        pump_until(vcx, |_| {
            if let Some(params) = agy_prompt() {
                received_agy = Some(params);
                true
            } else {
                false
            }
        });
        let req = received_agy.unwrap();
        assert_eq!(req["prompt"][0]["text"], "Verify layout");
        vcx.update_window_entity(&agy, |v, w, cx| {
            let turn_id = v.bridge_active_turn_id().unwrap();
            v.handle_agy_event(
                AgyEvent::SessionUpdate {
                    session_id: "test-session".into(),
                    update: SessionUpdate::AgentMessageChunk("Layout verified".into()),
                },
                w,
                cx,
            );
            v.handle_agy_event(
                AgyEvent::PromptFinished {
                    turn_id,
                    stop_reason: "end_turn".into(),
                    usage: None,
                },
                w,
                cx,
            );
        });
        let (is_err, reverse_reply) = pump_call(vcx, reverse_call);
        assert!(!is_err);
        assert_eq!(reverse_reply["status"], "completed");
        assert_eq!(reverse_reply["reply"], "Layout verified");
    }

    #[gpui::test]
    async fn worker_list_tracks_conversation_and_preserves_parent_on_close_others(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let (parent_worker, _) = CodexWorker::capture_prompts();
        let (child_worker, _) = AgyWorker::capture_prompts();
        let mut handles = None;
        let (_, vcx) = cx.add_window_view(|w, cx| {
            let parent = cx.new(|cx| CodexPane::for_bridge_test(parent_worker, w, cx));
            let child = cx.new(|cx| AgyPane::for_bridge_test(child_worker, w, cx));
            let panel = cx.new(|cx| {
                let mut panel = TerminalView::new("test-project".into(), cx);
                let owner = panel.attach_codex_tab(None, parent.clone(), w, cx);
                let id = panel.attach_agy_tab(None, child, w, cx);
                panel.agent_bridge.worker_owners.insert(id, owner);
                panel
            });
            handles = Some((panel.clone(), parent));
            gpui_component::Root::new(panel, w, cx)
        });
        let (panel, parent) = handles.unwrap();
        vcx.update_window_entity(&parent, |pane, w, cx| {
            pane.on_event(CodexEvent::ThreadOpened("first".into()), w, cx)
        });
        vcx.update_window_entity(&panel, |panel, w, cx| {
            panel.bind_worker_view(3, 2, cx);
            panel.remove_other_tabs(2, w, cx);
            assert_eq!(panel.tab_ids(), vec![2]);
            assert_eq!(panel.worker_owner(3), Some(2));
            panel.inspect_worker(2, 3, w, cx);
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("worker-sheet").is_some());
        vcx.update_window_entity(&panel, |v, w, cx| v.close_active_tab(w, cx));
        vcx.update_window_entity(&parent, |pane, w, cx| {
            pane.on_event(CodexEvent::ThreadOpened("second".into()), w, cx)
        });
        vcx.run_until_parked();
        // GPUI keeps debug bounds for removed elements. Check the live list instead.
        vcx.update(|_, cx| assert_eq!(panel.read(cx).team_sessions(2, cx).count(), 0));
        vcx.update_window_entity(&parent, |pane, w, cx| {
            pane.on_event(CodexEvent::ThreadOpened("first".into()), w, cx)
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| assert_eq!(panel.read(cx).team_sessions(2, cx).count(), 1));
        vcx.update_window_entity(&panel, |v, w, cx| {
            v.remove_tab(2, w, cx);
            assert!(v.tabs.is_empty());
            assert!(v.worker_chats.is_empty());
        });
    }

    #[gpui::test]
    async fn parallel_starting_worker_dispatches_on_ready_and_owner_can_close(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let bridge = AgentBridge::start().unwrap();
        let (agy_worker, _) = AgyWorker::capture_prompts();
        let (codex_worker, codex_prompt) = CodexWorker::capture_prompts();
        let mut handles = None;
        let mut panel_handle = None;

        let (_, vcx) = cx.add_window_view(|w, cx| {
            let agy = cx.new(|cx| AgyPane::for_bridge_test(agy_worker, w, cx));
            let codex = cx.new(|cx| {
                let mut pane = CodexPane::for_bridge_test(codex_worker, w, cx);
                pane.set_starting_for_test();
                pane
            });
            let panel = cx.new(|cx| {
                let mut panel = TerminalView::new("test-project".into(), cx);
                panel.attach_test_bridge(Arc::clone(&bridge), w, cx);
                let agy_id = panel.attach_agy_tab(None, agy.clone(), w, cx);
                let reg =
                    bridge.register(agy_id, AgentProvider::Agy, panel.agent_bridge.tx.clone());
                let url = reg.url().to_owned();
                panel.agent_bridge.registrations.insert(agy_id, reg);
                let worker_id = panel.attach_codex_tab(None, codex.clone(), w, cx);
                panel.agent_bridge.worker_owners.insert(worker_id, agy_id);
                panel.bind_worker_view(worker_id, agy_id, cx);
                panel.active = panel.tabs.iter().position(|tab| tab.id == agy_id).unwrap();
                panel.sync_cells();
                handles = Some((codex.clone(), worker_id, url));
                panel
            });
            panel_handle = Some(panel.clone());
            gpui_component::Root::new(panel, w, cx)
        });

        let panel = panel_handle.unwrap();
        let (codex, worker_id, agy_url) = handles.unwrap();

        vcx.run_until_parked();
        assert_eq!(worker_id, 3);
        let row = "team-row-3";
        assert!(vcx.debug_bounds("terminal-tab-3").is_none());
        assert!(vcx.debug_bounds(row).is_some());
        let toggle = vcx.debug_bounds("team-toggle").unwrap();
        vcx.simulate_click(toggle.center(), Default::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(panel.read(cx).collapsed_teams.contains(&2)));
        let toggle = vcx.debug_bounds("team-toggle").unwrap();
        vcx.simulate_click(toggle.center(), Default::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(!panel.read(cx).collapsed_teams.contains(&2)));

        // Dispatch async while worker is still Starting.
        let url1 = agy_url.clone();
        let dispatch = thread::spawn(move || {
            mcp_call(
                &url1,
                "send_message",
                json!({
                    "agent_id": worker_id, "message": "Parallel audit", "wait": false,
                    "model": "reviewer", "reasoning_effort": "low"
                }),
            )
        });
        let (is_err, queued) = pump_call(vcx, dispatch);
        assert!(!is_err);
        assert_eq!(queued["status"], "starting");
        assert_eq!(queued["queued"], true);
        assert!(codex_prompt().is_none());

        // Start waiting BEFORE the worker finishes booting.
        let url2 = agy_url.clone();
        let waiter = thread::spawn(move || {
            mcp_call(&url2, "wait_for_agent", json!({ "agent_id": worker_id }))
        });
        pump_until(vcx, |vcx| {
            vcx.update(|_, cx| panel.read(cx).agent_bridge.waiters.len() >= 2)
        });

        // The connection opens before the picker arrives. Never dispatch on the CLI default.
        vcx.update_window_entity(&codex, |v, w, cx| {
            v.on_event(CodexEvent::Ready, w, cx);
        });
        vcx.run_until_parked();
        assert!(codex_prompt().is_none());
        vcx.update_window_entity(&codex, |v, w, cx| {
            use crate::services::codex::{CodexEffort, CodexModel};
            let model = CodexModel {
                id: "reviewer".into(),
                label: "Reviewer".into(),
                efforts: vec![CodexEffort {
                    id: "low".into(),
                    label: "Low".into(),
                }],
                default_effort: None,
                is_default: false,
            };
            v.on_event(CodexEvent::ModelsListed(vec![model]), w, cx);
        });
        pump_until(vcx, |_| codex_prompt().as_deref() == Some("Parallel audit"));
        let url = agy_url.clone();
        let picker = thread::spawn(move || {
            mcp_call(&url, "list_agent_models", json!({ "provider": "codex" }))
        });
        let (is_err, data) = pump_call(vcx, picker);
        assert!(!is_err);
        assert_eq!(data["agents"].as_array().unwrap().len(), 1);
        let worker = &data["agents"][0];
        assert_eq!(worker["model"], "reviewer");
        assert_eq!(worker["reasoning_effort"], "low");
        assert_eq!(worker["models"][0]["reasoning_efforts"], json!(["low"]));
        let bounds = vcx.debug_bounds(row).unwrap();
        vcx.simulate_click(bounds.center(), Default::default());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("worker-sheet").is_some());
        assert!(vcx.debug_bounds("codex-turn-1").is_some());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(panel.read(cx).inspected_worker.is_none());
            assert!(codex.read(cx).is_working());
            assert_eq!(codex.read(cx).bridge_turn_count(), 1);
            assert!(!panel.read(cx).tab_ids().contains(&worker_id));
        });
        vcx.update_window_entity(&codex, |v, w, cx| {
            v.on_event(CodexEvent::MessageComplete("Audit complete".into()), w, cx);
            v.on_event(CodexEvent::TurnFinished(CodexTurnStatus::Completed), w, cx);
        });
        let (is_err, result) = pump_call(vcx, waiter);
        assert!(!is_err);
        assert_eq!(result["status"], "completed");
        assert_eq!(result["reply"], "Audit complete");

        let url = agy_url.clone();
        let invalid = thread::spawn(move || {
            mcp_call(
                &url,
                "send_message",
                json!({
                    "agent_id": worker_id, "message": "Follow up", "wait": false,
                    "model": "reviewer", "reasoning_effort": "unsupported"
                }),
            )
        });
        let (is_err, error) = pump_call(vcx, invalid);
        assert!(is_err);
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("reasoning_effort")
        );
        assert!(codex_prompt().is_none());

        // Owner CAN close a worker tab it spawned.
        let url3 = agy_url.clone();
        let close_call = thread::spawn(move || {
            mcp_call(
                &url3,
                "stop_agent",
                json!({ "agent_id": worker_id, "close": true }),
            )
        });
        let (is_err, closed) = pump_call(vcx, close_call);
        assert!(!is_err);
        assert_eq!(closed["closed"], true);
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(!panel.read(cx).has_team(2)));
    }
}
