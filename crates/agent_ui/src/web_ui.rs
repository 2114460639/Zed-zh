//! Built-in Web UI: a small HTTP + WebSocket server that lets the user control
//! agent conversations from another device (phone / another computer).
//!
//! HTTP only serves the self-contained login/app page; after signing in with
//! the configured password (`agent.web_ui_password`), every piece of data —
//! thread list, streaming messages, tool calls, permission prompts — flows over
//! a single WebSocket connection.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentThreadEntry, PermissionOptions, SelectedPermissionOutcome,
    ThreadStatus,
};
use agent_client_protocol::v2::schema as acp_v2;
use agent_settings::AgentSettings;
use anyhow::{Context as _, Result, bail};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, Context, Entity, Global, Subscription, Task, Window,
};
use parking_lot::RwLock;
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use workspace::MultiWorkspace;

use crate::conversation_view::RootThreadUpdated;
use crate::thread_metadata_store::{
    ThreadId, ThreadMetadata, ThreadMetadataStore, ThreadMetadataStoreEvent, ThreadTitleChanged,
};
use crate::{Agent, AgentPanel, AgentThreadSource, ConversationView, StateChange};

const INDEX_HTML: &str = include_str!("web_ui/index.html");

const FLUSH_DELAY: Duration = Duration::from_millis(120);

struct GlobalWebUiServer(Entity<WebUiServer>);

impl Global for GlobalWebUiServer {}

/// Starts the Web UI server. Called once during application startup, after
/// `gpui_tokio::init`.
pub fn init(cx: &mut App) {
    if cx.has_global::<GlobalWebUiServer>() {
        return;
    }
    let server = cx.new(|cx| WebUiServer::new(cx));
    cx.set_global(GlobalWebUiServer(server));
}

#[derive(Clone, PartialEq, Eq)]
struct ListenerConfig {
    enabled: bool,
    port: u16,
    bind: String,
}

struct SharedState {
    outbound: broadcast::Sender<Arc<str>>,
    password: Arc<RwLock<String>>,
    commands_tx: mpsc::UnboundedSender<Value>,
}

pub struct WebUiServer {
    outbound: broadcast::Sender<Arc<str>>,
    password: Arc<RwLock<String>>,
    config: ListenerConfig,
    server_task: Option<Task<()>>,
    commands_tx: mpsc::UnboundedSender<Value>,
    watched_conversations: HashMap<ThreadId, (Entity<ConversationView>, Vec<Subscription>)>,
    watched_threads: HashMap<ThreadId, (Entity<AcpThread>, Subscription)>,
    pending_sends: HashMap<ThreadId, Vec<String>>,
    dirty: HashSet<ThreadId>,
    flush_task: Option<Task<()>>,
    threads_dirty: bool,
    _subscriptions: Vec<Subscription>,
}

impl WebUiServer {
    fn new(cx: &mut Context<Self>) -> Self {
        let (outbound, _) = broadcast::channel::<Arc<str>>(256);
        let (commands_tx, mut commands_rx) = mpsc::unbounded::<Value>();

        let settings = AgentSettings::get_global(cx);
        let password = Arc::new(RwLock::new(settings.web_ui_password.clone()));
        let config = ListenerConfig {
            enabled: settings.web_ui_enabled,
            port: settings.web_ui_port,
            bind: settings.web_ui_bind.clone(),
        };

        let mut subscriptions = Vec::new();
        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            subscriptions.push(cx.subscribe(
                &store,
                |this, _store, _event: &ThreadTitleChanged, cx| {
                    this.threads_dirty = true;
                    this.schedule_flush(cx);
                },
            ));
            subscriptions.push(cx.subscribe(
                &store,
                |this, _store, _event: &ThreadMetadataStoreEvent, cx| {
                    this.threads_dirty = true;
                    this.schedule_flush(cx);
                },
            ));
        }
        subscriptions.push(cx.observe_global::<SettingsStore>(|this, cx| {
            this.apply_settings(cx);
        }));

        cx.spawn(async move |this, cx| {
            while let Some(command) = commands_rx.next().await {
                if this
                    .update(cx, |this, cx| this.handle_command(command, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let mut server = Self {
            outbound,
            password,
            config,
            server_task: None,
            commands_tx,
            watched_conversations: HashMap::default(),
            watched_threads: HashMap::default(),
            pending_sends: HashMap::default(),
            dirty: HashSet::default(),
            flush_task: None,
            threads_dirty: false,
            _subscriptions: subscriptions,
        };
        server.start_listener(cx);
        server
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let settings = AgentSettings::get_global(cx);
        *self.password.write() = settings.web_ui_password.clone();
        let config = ListenerConfig {
            enabled: settings.web_ui_enabled,
            port: settings.web_ui_port,
            bind: settings.web_ui_bind.clone(),
        };
        if config != self.config {
            self.config = config;
            self.start_listener(cx);
        }
    }

    fn start_listener(&mut self, cx: &mut Context<Self>) {
        // Dropping the previous task aborts the old accept loop.
        self.server_task = None;
        if !self.config.enabled {
            log::info!("Web UI server is disabled");
            return;
        }
        let addr = format!("{}:{}", self.config.bind, self.config.port);
        let state = Arc::new(SharedState {
            outbound: self.outbound.clone(),
            password: self.password.clone(),
            commands_tx: self.commands_tx.clone(),
        });
        let task = gpui_tokio::Tokio::spawn(cx, async move {
            let listener = TcpListener::bind(&addr)
                .await
                .with_context(|| format!("failed to bind the Web UI server to {addr}"))?;
            log::info!("Web UI server listening on http://{addr}");
            run_accept_loop(listener, state).await
        });
        let wrapper = cx.spawn(async move |_this, _cx| match task.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::error!("Web UI server stopped: {error:#}"),
            Err(error) => log::error!("Web UI server task failed: {error}"),
        });
        self.server_task = Some(wrapper);
    }

    fn broadcast(&self, value: Value) {
        let text: Arc<str> = Arc::from(value.to_string());
        let _ = self.outbound.send(text);
    }

    fn mark_thread_dirty(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        self.dirty.insert(thread_id);
        self.schedule_flush(cx);
    }

    fn schedule_flush(&mut self, cx: &mut Context<Self>) {
        if self.flush_task.is_some() {
            return;
        }
        let timer = cx.background_executor().timer(FLUSH_DELAY);
        self.flush_task = Some(cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                this.flush_task = None;
                this.flush(cx);
            })
            .ok();
        }));
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<ThreadId> = self.dirty.drain().collect();
        let threads_dirty = std::mem::take(&mut self.threads_dirty);
        if threads_dirty {
            self.broadcast_thread_list(cx);
        }
        for thread_id in ids {
            let snapshot = self.thread_snapshot(thread_id, cx);
            self.broadcast(json!({"type": "thread", "thread": snapshot}));
        }
    }

    fn thread_list(&self, cx: &App) -> Vec<Value> {
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return Vec::new();
        };
        let store = store.read(cx);
        let mut threads: Vec<Value> = store
            .entries()
            .filter(|meta| !meta.archived)
            .map(|meta| {
                json!({
                    "id": meta.thread_id.to_key_string(),
                    "title": meta.display_title().to_string(),
                    "updated_at": meta.updated_at.to_rfc3339(),
                    "folder_paths": folder_paths_json(meta),
                    "is_draft": meta.is_draft(),
                    "running": self.thread_status(&meta.thread_id, cx) == "generating",
                })
            })
            .collect();
        threads.sort_by(|a, b| {
            b.get("updated_at")
                .and_then(Value::as_str)
                .cmp(&a.get("updated_at").and_then(Value::as_str))
        });
        threads
    }

    fn broadcast_thread_list(&self, cx: &App) {
        let threads = self.thread_list(cx);
        self.broadcast(json!({"type": "threads", "threads": threads}));
    }

    fn thread_status(&self, thread_id: &ThreadId, cx: &App) -> &'static str {
        let Some(acp) = self.acp_thread_for(thread_id, cx) else {
            return "idle";
        };
        match acp.read(cx).status() {
            ThreadStatus::Generating => "generating",
            ThreadStatus::Unconfirmed => "unconfirmed",
            ThreadStatus::Idle => "idle",
        }
    }

    fn acp_thread_for(&self, thread_id: &ThreadId, cx: &App) -> Option<Entity<AcpThread>> {
        if let Some((acp, _)) = self.watched_threads.get(thread_id) {
            return Some(acp.clone());
        }
        let cv = self.conversation_view_for(thread_id, cx)?;
        cv.read(cx).root_thread(cx)
    }

    fn conversation_view_for(
        &self,
        thread_id: &ThreadId,
        cx: &App,
    ) -> Option<Entity<ConversationView>> {
        if let Some((cv, _)) = self.watched_conversations.get(thread_id) {
            return Some(cv.clone());
        }
        read_agent_panel(cx, |panel, cx| {
            panel
                .read(cx)
                .conversation_view_for_id(thread_id, cx)
                .cloned()
        })
        .flatten()
    }

    fn thread_snapshot(&self, thread_id: ThreadId, cx: &App) -> Value {
        let metadata = ThreadMetadataStore::try_global(cx)
            .and_then(|store| store.read(cx).entry(thread_id).cloned());
        let title = metadata
            .as_ref()
            .map(|meta| meta.display_title().to_string())
            .unwrap_or_default();
        let folder_paths = metadata
            .as_ref()
            .map(folder_paths_json)
            .unwrap_or_default();

        let cv = self.conversation_view_for(&thread_id, cx);
        let acp = cv
            .as_ref()
            .and_then(|cv| cv.read(cx).root_thread(cx))
            .or_else(|| {
                self.watched_threads
                    .get(&thread_id)
                    .map(|(acp, _)| acp.clone())
            });

        let (status, entries, pending_permissions, error) = if let Some(acp) = &acp {
            let thread = acp.read(cx);
            let status = match thread.status() {
                ThreadStatus::Generating => "generating",
                ThreadStatus::Unconfirmed => "unconfirmed",
                ThreadStatus::Idle => "idle",
            };
            let entries: Vec<Value> = thread
                .entries()
                .iter()
                .map(|entry| {
                    let (kind, label) = match entry {
                        AgentThreadEntry::UserMessage(_) => ("user", None),
                        AgentThreadEntry::AssistantMessage(_) => ("assistant", None),
                        AgentThreadEntry::SessionMessage(_) => ("assistant", None),
                        AgentThreadEntry::ToolCall(call) => {
                            ("tool", Some(call.label.read(cx).source().to_string()))
                        }
                        AgentThreadEntry::ContextCompaction(_) => ("compaction", None),
                        AgentThreadEntry::Elicitation(_) => ("elicitation", None),
                    };
                    let markdown = strip_entry_heading(kind, &entry.to_markdown(cx));
                    let mut value = json!({
                        "kind": kind,
                        "markdown": markdown,
                    });
                    if let Some(label) = label {
                        value["label"] = json!(label);
                    }
                    value
                })
                .collect();
            let pending_permissions: Vec<Value> = thread
                .pending_permission_requests()
                .map(|request| {
                    let tool = request.legacy_tool_call_id().and_then(|tool_call_id| {
                        thread
                            .tool_call(tool_call_id)
                            .map(|(_, call)| call.to_markdown(cx))
                    });
                    let mut options = Vec::new();
                    if let Some(permission_options) = request.legacy_options() {
                        match permission_options {
                            PermissionOptions::Flat(flat) => {
                                for option in flat {
                                    options.push(permission_option_json(option));
                                }
                            }
                            PermissionOptions::Dropdown(choices)
                            | PermissionOptions::DropdownWithPatterns { choices, .. } => {
                                for choice in choices {
                                    options.push(permission_option_json(&choice.allow));
                                    options.push(permission_option_json(&choice.deny));
                                }
                            }
                        }
                    }
                    json!({
                        "request_id": serde_json::to_value(&request.id).unwrap_or(Value::Null),
                        "title": tool,
                        "options": options,
                    })
                })
                .collect();
            let error = thread
                .local_execution_error()
                .map(|error| format!("{error:#}"));
            (status, entries, pending_permissions, error)
        } else if cv.is_some() {
            ("loading", Vec::new(), Vec::new(), None)
        } else {
            ("idle", Vec::new(), Vec::new(), None)
        };

        json!({
            "id": thread_id.to_key_string(),
            "title": title,
            "folder_paths": folder_paths,
            "status": status,
            "entries": entries,
            "pending_permissions": pending_permissions,
            "error": error,
            "updated_at": metadata.as_ref().map(|meta| meta.updated_at.to_rfc3339()),
        })
    }

    fn handle_command(&mut self, command: Value, cx: &mut Context<Self>) {
        let kind = command
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match kind.as_str() {
            "list_threads" => {
                let threads = self.thread_list(cx);
                self.broadcast(json!({"type": "threads", "threads": threads}));
            }
            "new_thread" => self.new_thread(cx),
            "open_thread" => {
                let Some(thread_id) = command
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .and_then(parse_thread_id)
                else {
                    self.broadcast(json!({"type": "error", "message": "无效的对话 ID"}));
                    return;
                };
                self.open_thread(thread_id, cx);
            }
            "send" => {
                let Some(thread_id) = command
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .and_then(parse_thread_id)
                else {
                    return;
                };
                let text = command
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if text.is_empty() {
                    return;
                }
                self.send_message(thread_id, text, cx);
            }
            "cancel" => {
                let Some(thread_id) = command
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .and_then(parse_thread_id)
                else {
                    return;
                };
                self.cancel_thread(thread_id, cx);
            }
            "authorize" => self.authorize(command, cx),
            _ => {}
        }
    }

    fn open_thread(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        match self.ensure_conversation(thread_id, cx) {
            Ok(_) => {
                let snapshot = self.thread_snapshot(thread_id, cx);
                self.broadcast(json!({"type": "thread", "thread": snapshot}));
            }
            Err(error) => {
                self.broadcast(json!({"type": "error", "message": format!("{error:#}")}));
            }
        }
    }

    fn new_thread(&mut self, cx: &mut Context<Self>) {
        let result = with_agent_panel_mut(cx, |panel, window, cx| {
            if !panel.read(cx).has_open_project(cx) {
                return None;
            }
            panel.update(cx, |panel, cx| {
                panel.activate_new_thread(false, AgentThreadSource::AgentPanel, window, cx);
            });
            panel
                .read(cx)
                .active_conversation_view()
                .cloned()
                .map(|cv| (cv.read(cx).thread_id, cv))
        });
        match result {
            Some(Some((thread_id, cv))) => {
                self.watch_conversation(thread_id, cv, cx);
                let snapshot = self.thread_snapshot(thread_id, cx);
                self.broadcast(json!({"type": "thread", "thread": snapshot}));
                self.threads_dirty = true;
                self.schedule_flush(cx);
            }
            Some(None) => {
                self.broadcast(
                    json!({"type": "error", "message": "请先在桌面端打开一个项目，再新建对话"}),
                );
            }
            None => {
                self.broadcast(
                    json!({"type": "error", "message": "没有可用的 Zed 窗口，请先在桌面端打开 Zed"}),
                );
            }
        }
    }

    /// Returns the conversation view for `thread_id`, loading it into the
    /// desktop agent panel when it is not open yet.
    fn ensure_conversation(
        &mut self,
        thread_id: ThreadId,
        cx: &mut Context<Self>,
    ) -> Result<Option<Entity<ConversationView>>> {
        if let Some(cv) = self.conversation_view_for(&thread_id, cx) {
            self.watch_conversation(thread_id, cv.clone(), cx);
            return Ok(Some(cv));
        }
        let metadata = ThreadMetadataStore::try_global(cx)
            .and_then(|store| store.read(cx).entry(thread_id).cloned());
        let Some(metadata) = metadata else {
            bail!("对话不存在");
        };
        let agent: Agent = metadata.agent_id.clone().into();
        let work_dirs = Some(metadata.folder_paths().clone());
        let loaded = with_agent_panel_mut(cx, |panel, window, cx| {
            if !panel.read(cx).has_open_project(cx) {
                return None;
            }
            panel.update(cx, |panel, cx| {
                panel.load_agent_thread(
                    agent,
                    thread_id,
                    work_dirs,
                    None,
                    false,
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
            });
            panel
                .read(cx)
                .conversation_view_for_id(&thread_id, cx)
                .cloned()
        });
        match loaded {
            Some(Some(cv)) => {
                self.watch_conversation(thread_id, cv.clone(), cx);
                Ok(Some(cv))
            }
            Some(None) => bail!("请先在桌面端打开一个项目"),
            None => bail!("没有可用的 Zed 窗口，请先在桌面端打开 Zed"),
        }
    }

    fn watch_conversation(
        &mut self,
        thread_id: ThreadId,
        cv: Entity<ConversationView>,
        cx: &mut Context<Self>,
    ) {
        let already = self
            .watched_conversations
            .get(&thread_id)
            .is_some_and(|(existing, _)| existing.entity_id() == cv.entity_id());
        if !already {
            let mut subscriptions = Vec::new();
            subscriptions.push(cx.subscribe(
                &cv,
                move |this, cv, _event: &RootThreadUpdated, cx| {
                    this.watch_acp_thread(thread_id, &cv, cx);
                    this.mark_thread_dirty(thread_id, cx);
                },
            ));
            subscriptions.push(cx.subscribe(
                &cv,
                move |this, _cv, _event: &StateChange, cx| {
                    this.mark_thread_dirty(thread_id, cx);
                },
            ));
            self.watched_conversations
                .insert(thread_id, (cv.clone(), subscriptions));
        }
        self.watch_acp_thread(thread_id, &cv, cx);
    }

    fn watch_acp_thread(
        &mut self,
        thread_id: ThreadId,
        cv: &Entity<ConversationView>,
        cx: &mut Context<Self>,
    ) {
        let Some(acp) = cv.read(cx).root_thread(cx) else {
            return;
        };
        let already = self
            .watched_threads
            .get(&thread_id)
            .is_some_and(|(existing, _)| existing.entity_id() == acp.entity_id());
        if !already {
            let subscription = cx.subscribe(
                &acp,
                move |this, _acp, _event: &AcpThreadEvent, cx| {
                    this.mark_thread_dirty(thread_id, cx);
                },
            );
            self.watched_threads
                .insert(thread_id, (acp.clone(), subscription));
        }
        if let Some(pending) = self.pending_sends.remove(&thread_id) {
            for text in pending {
                self.send_message(thread_id, text, cx);
            }
        }
    }

    fn send_message(&mut self, thread_id: ThreadId, text: String, cx: &mut Context<Self>) {
        let cv = match self.ensure_conversation(thread_id, cx) {
            Ok(cv) => cv,
            Err(error) => {
                self.broadcast(json!({"type": "error", "message": format!("{error:#}")}));
                return;
            }
        };
        let Some(cv) = cv else {
            self.pending_sends.entry(thread_id).or_default().push(text);
            return;
        };
        let Some(thread_view) = cv.read(cx).root_thread_view() else {
            self.pending_sends.entry(thread_id).or_default().push(text);
            return;
        };
        let submitted = with_agent_panel_mut(cx, |_panel, window, cx| {
            thread_view.update(cx, |view, cx| {
                let blocks = vec![acp_v2::ContentBlock::Text(acp_v2::TextContent::new(text))];
                let contents = Task::ready(Ok(Some((blocks, Vec::new()))));
                view.send_content(contents, false, window, cx);
            });
        });
        if submitted.is_none() {
            self.broadcast(
                json!({"type": "error", "message": "没有可用的 Zed 窗口，请先在桌面端打开 Zed"}),
            );
            return;
        }
        self.threads_dirty = true;
        self.mark_thread_dirty(thread_id, cx);
    }

    fn cancel_thread(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        let Some(cv) = self.conversation_view_for(&thread_id, cx) else {
            return;
        };
        cv.update(cx, |cv, cx| cv.cancel_generation(cx));
        self.mark_thread_dirty(thread_id, cx);
    }

    fn authorize(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(thread_id) = command
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(parse_thread_id)
        else {
            return;
        };
        let Some(request_id) = command
            .get("request_id")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
        else {
            return;
        };
        let Some(option_id) = command.get("option_id").and_then(Value::as_str) else {
            return;
        };
        let Some(kind) = command
            .get("kind")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
        else {
            return;
        };
        let Some(cv) = self.conversation_view_for(&thread_id, cx) else {
            return;
        };
        let Some(thread_view) = cv.read(cx).root_thread_view() else {
            return;
        };
        let session_id = thread_view.read(cx).session_id.clone();
        let outcome = SelectedPermissionOutcome::new(
            acp_v2::PermissionOptionId::new(option_id.to_string()),
            kind,
        );
        let authorized = with_agent_panel_mut(cx, |_panel, window, cx| {
            thread_view.update(cx, |view, cx| {
                view.authorize_permission_request(session_id, request_id, outcome, window, cx);
            });
        });
        if authorized.is_none() {
            return;
        }
        self.mark_thread_dirty(thread_id, cx);
    }
}

/// Drops the leading "## User" / "## Assistant" heading that
/// `AgentThreadEntry::to_markdown` adds, so the web UI can style entries itself.
fn strip_entry_heading(kind: &str, markdown: &str) -> String {
    if !matches!(kind, "user" | "assistant") {
        return markdown.to_string();
    }
    let mut lines = markdown.lines();
    if let Some(first) = lines.next() {
        let heading = first.trim();
        if matches!(
            heading,
            "## User" | "## Assistant" | "## Agent" | "## System"
        ) {
            let rest: String = lines.collect::<Vec<_>>().join("\n");
            return rest.trim_start_matches('\n').trim_end().to_string();
        }
    }
    markdown.to_string()
}

fn parse_thread_id(value: &str) -> Option<ThreadId> {
    serde_json::from_value(Value::String(value.to_string())).ok()
}

fn folder_paths_json(meta: &ThreadMetadata) -> Vec<String> {
    meta.folder_paths()
        .paths()
        .iter()
        .map(|path| path.display().to_string())
        .collect()
}

fn permission_option_json(option: &acp_v2::PermissionOption) -> Value {
    json!({
        "id": option.option_id.0.to_string(),
        "name": option.name,
        "kind": serde_json::to_value(&option.kind).unwrap_or(Value::Null),
    })
}

fn read_agent_panel<R>(cx: &App, f: impl FnOnce(Entity<AgentPanel>, &App) -> R) -> Option<R> {
    let handle = cx
        .windows()
        .into_iter()
        .filter_map(|handle| handle.downcast::<MultiWorkspace>())
        .find(|handle| {
            handle
                .read_with(cx, |multi_workspace, cx| {
                    let workspace = multi_workspace.workspace().clone();
                    workspace.read(cx).panel::<AgentPanel>(cx).is_some()
                })
                .unwrap_or(false)
        })?;
    handle
        .read_with(cx, |multi_workspace, cx| {
            let workspace = multi_workspace.workspace().clone();
            let panel = workspace.read(cx).panel::<AgentPanel>(cx)?;
            Some(f(panel, cx))
        })
        .ok()
        .flatten()
}

fn with_agent_panel_mut<R>(
    cx: &mut App,
    f: impl FnOnce(Entity<AgentPanel>, &mut Window, &mut App) -> R,
) -> Option<R> {
    let handle = cx
        .windows()
        .into_iter()
        .filter_map(|handle| handle.downcast::<MultiWorkspace>())
        .find(|handle| {
            handle
                .read_with(cx, |multi_workspace, cx| {
                    let workspace = multi_workspace.workspace().clone();
                    workspace.read(cx).panel::<AgentPanel>(cx).is_some()
                })
                .unwrap_or(false)
        })
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|handle| handle.downcast::<MultiWorkspace>())
        })?;
    let mut f = Some(f);
    let result = handle.update(cx, |multi_workspace, window, cx| {
        let workspace = multi_workspace.workspace().clone();
        let panel = workspace.read(cx).panel::<AgentPanel>(cx).or_else(|| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_panel::<AgentPanel>(window, cx);
            });
            workspace.read(cx).panel::<AgentPanel>(cx)
        })?;
        let f = f.take()?;
        Some(f(panel, window, cx))
    });
    match result {
        Ok(Some(result)) => Some(result),
        _ => None,
    }
}

async fn run_accept_loop(listener: TcpListener, state: Arc<SharedState>) -> Result<()> {
    loop {
        let (stream, peer) = listener
            .accept()
            .await
            .context("failed to accept a Web UI connection")?;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_connection(stream, state).await {
                log::debug!("Web UI connection from {peer} ended: {error:#}");
            }
        });
    }
}

async fn handle_connection(stream: TcpStream, state: Arc<SharedState>) -> Result<()> {
    let mut peek_buf = [0u8; 4096];
    let mut head = Vec::new();
    for _ in 0..400 {
        let n = stream.peek(&mut peek_buf).await?;
        if n == 0 {
            return Ok(());
        }
        head = peek_buf[..n].to_vec();
        if head.windows(4).any(|window| window == b"\r\n\r\n") || head.len() >= peek_buf.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let head_text = String::from_utf8_lossy(&head);
    let request_line = head_text.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let path_only = path.split('?').next().unwrap_or(path);
    let is_websocket = head_text.to_ascii_lowercase().contains("upgrade: websocket");

    if is_websocket && path_only == "/ws" {
        return handle_websocket(stream, state).await;
    }

    let (status, content_type, body): (&str, &str, &str) = if method == "GET"
        && (path_only == "/" || path_only == "/index.html")
    {
        ("200 OK", "text/html; charset=utf-8", INDEX_HTML)
    } else if method == "GET" && path_only == "/favicon.ico" {
        ("204 No Content", "image/x-icon", "")
    } else {
        ("404 Not Found", "text/plain; charset=utf-8", "Not Found")
    };
    // Consume the HTTP request head before responding; closing a socket with
    // unread request bytes pending makes Windows send RST, which can truncate
    // the response.
    let mut stream = stream;
    let mut drained = Vec::new();
    let mut chunk = [0u8; 2048];
    while !drained.windows(4).any(|window| window == b"\r\n\r\n")
        && drained.len() < 64 * 1024
    {
        match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => drained.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) => break,
        }
    }
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn handle_websocket(stream: TcpStream, state: Arc<SharedState>) -> Result<()> {
    use async_tungstenite::tungstenite::Message as WsMessage;

    let mut ws = async_tungstenite::tokio::accept_async(stream)
        .await
        .context("websocket handshake failed")?;

    let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let message = match tokio::time::timeout_at(auth_deadline, ws.next()).await {
            Ok(Some(Ok(message))) => message,
            _ => return Ok(()),
        };
        let WsMessage::Text(text) = message else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("auth") {
            continue;
        }
        let password = value
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if password == state.password.read().as_str() {
            ws.send(WsMessage::Text(
                json!({"type": "auth_ok"}).to_string().into(),
            ))
            .await?;
            break;
        }
        let _ = ws
            .send(WsMessage::Text(
                json!({"type": "auth_error", "message": "密钥错误"}).to_string().into(),
            ))
            .await;
        let _ = ws.close(None).await;
        return Ok(());
    }

    let (mut sink, mut stream) = ws.split();
    let mut outbound = state.outbound.subscribe();
    loop {
        tokio::select! {
            broadcast = outbound.recv() => match broadcast {
                Ok(text) => {
                    if sink.send(WsMessage::Text(text.to_string().into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            incoming = stream.next() => match incoming {
                Some(Ok(WsMessage::Text(text))) => {
                    if let Ok(value) = serde_json::from_str::<Value>(&text)
                        && state.commands_tx.unbounded_send(value).is_err()
                    {
                        break;
                    }
                }
                Some(Ok(WsMessage::Ping(payload))) => {
                    let _ = sink.send(WsMessage::Pong(payload)).await;
                }
                Some(Ok(WsMessage::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            },
        }
    }
    Ok(())
}
