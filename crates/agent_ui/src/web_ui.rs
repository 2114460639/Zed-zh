//! Built-in Web UI: a small HTTP + WebSocket server that lets the user control
//! agent conversations from another device (phone / another computer).
//!
//! HTTP only serves the self-contained login/app page; after signing in with
//! the configured password (`agent.web_ui_password`), every piece of data —
//! project groups, thread list, streaming messages, tool calls, permission
//! prompts, model / thinking / profile controls and settings — flows over a
//! single WebSocket connection.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentThreadEntry, PermissionOptions, SelectedPermissionOutcome,
    ThreadStatus,
};
use agent_client_protocol::v2::schema as acp_v2;
use agent_settings::{AgentProfile, AgentProfileId, AgentSettings};
use anyhow::{Context as _, Result, bail};
use db::kvp::KeyValueStore;
use fs::Fs;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, Global, ReadGlobal as _, Subscription,
    Task, WeakEntity, Window,
};
use language_model::{LanguageModel, LanguageModelRegistry, SelectedModel};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use settings::{LanguageModelSelection, Settings as _, SettingsStore, ToolPermissionMode};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use workspace::{MultiWorkspace, OpenMode, PathList, ProjectGroupKey, RemovalIntent};

use crate::agent_panel::CreateThreadOptions;
use crate::conversation_view::RootThreadUpdated;
use crate::thread_metadata_store::{
    ThreadId, ThreadMetadata, ThreadMetadataStore, ThreadMetadataStoreEvent, ThreadTitleChanged,
};
use crate::{Agent, AgentPanel, AgentThreadSource, ConversationView, StateChange};

const INDEX_HTML: &str = include_str!("web_ui/index.html");

const FLUSH_DELAY: Duration = Duration::from_millis(120);
const PROJECT_STATE_KEY: &str = "web_ui_project_state";

#[derive(Default, Serialize, Deserialize)]
struct ProjectUiState {
    #[serde(default)]
    names: HashMap<String, String>,
    #[serde(default)]
    order: Vec<String>,
    #[serde(default)]
    hidden: HashSet<String>,
}

struct GlobalWebUiServer(#[allow(dead_code)] Entity<WebUiServer>);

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
    allowlist: Arc<RwLock<String>>,
    commands_tx: mpsc::UnboundedSender<Value>,
}

pub struct WebUiServer {
    outbound: broadcast::Sender<Arc<str>>,
    password: Arc<RwLock<String>>,
    allowlist: Arc<RwLock<String>>,
    config: ListenerConfig,
    server_task: Option<Task<()>>,
    commands_tx: mpsc::UnboundedSender<Value>,
    project_state: ProjectUiState,
    watched_conversations: HashMap<ThreadId, (Entity<ConversationView>, Vec<Subscription>)>,
    watched_threads: HashMap<ThreadId, (Entity<AcpThread>, Subscription)>,
    pending_sends: HashMap<ThreadId, Vec<String>>,
    dirty: HashSet<ThreadId>,
    flush_task: Option<Task<()>>,
    threads_dirty: bool,
    meta_dirty: bool,
    _subscriptions: Vec<Subscription>,
}

impl WebUiServer {
    fn new(cx: &mut Context<Self>) -> Self {
        let (outbound, _) = broadcast::channel::<Arc<str>>(256);
        let (commands_tx, mut commands_rx) = mpsc::unbounded::<Value>();

        let settings = AgentSettings::get_global(cx);
        let password = Arc::new(RwLock::new(settings.web_ui_password.clone()));
        let allowlist = Arc::new(RwLock::new(settings.web_ui_allowlist.clone()));
        let project_state = KeyValueStore::global(cx)
            .read_kvp(PROJECT_STATE_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str::<ProjectUiState>(&json).ok())
            .unwrap_or_default();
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
            this.meta_dirty = true;
            this.apply_settings(cx);
            this.schedule_flush(cx);
        }));
        subscriptions.push(cx.observe(&LanguageModelRegistry::global(cx), |this, _registry, cx| {
            this.meta_dirty = true;
            this.schedule_flush(cx);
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
            allowlist,
            config,
            server_task: None,
            commands_tx,
            project_state,
            watched_conversations: HashMap::default(),
            watched_threads: HashMap::default(),
            pending_sends: HashMap::default(),
            dirty: HashSet::default(),
            flush_task: None,
            threads_dirty: false,
            meta_dirty: false,
            _subscriptions: subscriptions,
        };
        server.start_listener(cx);
        server
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let settings = AgentSettings::get_global(cx);
        *self.password.write() = settings.web_ui_password.clone();
        *self.allowlist.write() = settings.web_ui_allowlist.clone();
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
            allowlist: self.allowlist.clone(),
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
        let meta_dirty = std::mem::take(&mut self.meta_dirty);
        if meta_dirty {
            self.broadcast_meta(cx);
        }
        if threads_dirty {
            self.broadcast_thread_list(cx);
        }
        for thread_id in ids {
            let snapshot = self.thread_snapshot(thread_id, cx);
            self.broadcast(json!({"type": "thread", "thread": snapshot}));
        }
    }

    // ---------------------------------------------------------------------
    // Meta: models, profiles, settings
    // ---------------------------------------------------------------------

    fn meta_json(&self, cx: &App) -> Value {
        let registry = LanguageModelRegistry::read_global(cx);
        let mut providers = Vec::new();
        for provider in registry.providers() {
            if !provider.is_authenticated(cx) {
                continue;
            }
            let models: Vec<Value> = provider
                .provided_models(cx)
                .iter()
                .map(model_json)
                .collect();
            providers.push(json!({
                "id": provider.id().0.to_string(),
                "name": provider.name().0.to_string(),
                "models": models,
            }));
        }

        let profiles: Vec<Value> = AgentProfile::available_profiles(cx)
            .iter()
            .map(|(id, name)| json!({"id": id.as_str(), "name": name.to_string()}))
            .collect();

        let settings = AgentSettings::get_global(cx);
        let settings_json = json!({
            "web_ui_enabled": settings.web_ui_enabled,
            "web_ui_port": settings.web_ui_port,
            "web_ui_bind": settings.web_ui_bind,
            "web_ui_password": settings.web_ui_password,
            "web_ui_allowlist": settings.web_ui_allowlist,
            "default_model": settings.default_model.as_ref().map(|model| json!({
                "provider": model.provider.0,
                "model": model.model,
            })),
            "default_profile": settings.default_profile.as_str(),
            "auto_save_edits": settings.auto_save_edits,
            "auto_keep_edits": settings.auto_keep_edits,
            "auto_generate_thread_titles": settings.auto_generate_thread_titles,
            "show_turn_stats": settings.show_turn_stats,
            "tool_permission_default": serde_json::to_value(settings.tool_permissions.default)
                .unwrap_or(Value::Null),
            "browser_cdp_url": settings.browser_cdp_url,
            "quota_ai_parse": settings.quota_ai_parse,
        });

        json!({
            "type": "meta",
            "providers": providers,
            "profiles": profiles,
            "settings": settings_json,
        })
    }

    fn broadcast_meta(&self, cx: &App) {
        self.broadcast(self.meta_json(cx));
    }

    // ---------------------------------------------------------------------
    // Thread list grouped by project
    // ---------------------------------------------------------------------

    fn thread_groups(&self, cx: &App) -> Vec<Value> {
        struct Group {
            name: String,
            paths: Vec<String>,
            open: bool,
            latest: Option<chrono::DateTime<chrono::Utc>>,
            threads: Vec<Value>,
        }

        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        let project_names = &self.project_state.names;
        let ensure_group = |groups: &mut BTreeMap<String, Group>, paths: &PathList, open: bool| -> String {
            let path_vec: Vec<String> = paths
                .paths()
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            let key = path_vec.join("\n");
            let default_name = path_vec
                .first()
                .map(|path| {
                    Path::new(path)
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.clone())
                })
                .unwrap_or_else(|| "未命名项目".to_string());
            let name = project_names
                .get(&key)
                .filter(|name| !name.trim().is_empty())
                .cloned()
                .unwrap_or(default_name);
            let group = groups.entry(key.clone()).or_insert_with(|| Group {
                name,
                paths: path_vec,
                open: false,
                latest: None,
                threads: Vec::new(),
            });
            group.open |= open;
            key
        };
        let hidden = &self.project_state.hidden;

        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            let store = store.read(cx);
            let mut entries: Vec<&ThreadMetadata> =
                store.entries().filter(|meta| !meta.archived).collect();
            entries.sort_by_key(|meta| {
                std::cmp::Reverse(meta.interacted_at.unwrap_or(meta.updated_at))
            });
            for meta in entries {
                let group_paths = if meta.main_worktree_paths().is_empty() {
                    meta.folder_paths()
                } else {
                    meta.main_worktree_paths()
                };
                let hidden_key = group_paths
                    .paths()
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                if hidden.contains(&hidden_key) {
                    continue;
                }
                let key = ensure_group(&mut groups, group_paths, false);
                let display_time = meta.interacted_at.unwrap_or(meta.updated_at);
                let running = self.thread_status(&meta.thread_id, cx) == "generating";
                let thread_json = json!({
                    "id": meta.thread_id.to_key_string(),
                    "title": meta.display_title().to_string(),
                    "updated_at": display_time.to_rfc3339(),
                    "folder_paths": folder_paths_json(meta),
                    "is_draft": meta.is_draft(),
                    "running": running,
                });
                if let Some(group) = groups.get_mut(&key) {
                    group.threads.push(thread_json);
                    if group.latest.is_none_or(|latest| display_time > latest) {
                        group.latest = Some(display_time);
                    }
                }
            }
        }

        // Include currently open projects even when they have no threads yet.
        if let Some(app_state) = workspace::AppState::try_global(cx) {
            let workspaces: Vec<WeakEntity<workspace::Workspace>> = app_state
                .workspace_store
                .read(cx)
                .workspaces()
                .cloned()
                .collect();
            for weak_workspace in workspaces {
                let Some(workspace) = weak_workspace.upgrade() else {
                    continue;
                };
                let root_paths = workspace.read_with(cx, |workspace, cx| workspace.root_paths(cx));
                let paths = PathList::new(&root_paths);
                if paths.is_empty() {
                    continue;
                }
                let hidden_key = paths
                    .paths()
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                if hidden.contains(&hidden_key) {
                    continue;
                }
                ensure_group(&mut groups, &paths, true);
            }
        }

        let mut sorted_groups: Vec<Group> = groups.into_values().collect();
        sorted_groups.sort_by(|a, b| match (a.latest, b.latest) {
            (Some(a_time), Some(b_time)) => b_time.cmp(&a_time),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.name.cmp(&b.name),
        });
        if !self.project_state.order.is_empty() {
            let order_index: HashMap<&str, usize> = self
                .project_state
                .order
                .iter()
                .enumerate()
                .map(|(index, key)| (key.as_str(), index))
                .collect();
            sorted_groups.sort_by(|a, b| {
                let a_key = a.paths.join("\n");
                let b_key = b.paths.join("\n");
                match (order_index.get(a_key.as_str()), order_index.get(b_key.as_str())) {
                    (Some(a_index), Some(b_index)) => a_index.cmp(b_index),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
            });
        }

        sorted_groups
            .into_iter()
            .map(|group| {
                json!({
                    "key": group.paths.join("\n"),
                    "name": group.name,
                    "paths": group.paths,
                    "open": group.open,
                    "threads": group.threads,
                })
            })
            .collect()
    }

    fn broadcast_thread_list(&self, cx: &App) {
        let groups = self.thread_groups(cx);
        self.broadcast(json!({"type": "threads", "groups": groups}));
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

    // ---------------------------------------------------------------------
    // Thread snapshot
    // ---------------------------------------------------------------------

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

        let mut model_json_value: Option<Value> = None;
        let mut profile_json_value: Option<Value> = None;
        let mut thinking_json_value: Option<Value> = None;
        if let Some(native) = cv
            .as_ref()
            .and_then(|cv| cv.read(cx).as_native_thread(cx))
        {
            let thread = native.read(cx);
            model_json_value = thread.model().map(model_json);
            let profile_id = thread.profile().clone();
            let profile_name = AgentSettings::get_global(cx)
                .profiles
                .get(&profile_id)
                .map(|profile| profile.name.to_string())
                .unwrap_or_else(|| profile_id.as_str().to_string());
            profile_json_value = Some(json!({
                "id": profile_id.as_str(),
                "name": profile_name,
            }));
            thinking_json_value = Some(json!({
                "enabled": thread.thinking_enabled(),
                "effort": thread.thinking_effort().cloned(),
            }));
        }

        let (status, entries, pending_permissions, error, usage) = if let Some(acp) = &acp {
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
            let usage = thread.token_usage().map(|usage| {
                let ratio = match (usage.used_tokens, usage.max_tokens) {
                    (Some(used), Some(max)) if max > 0 => {
                        Some(used as f64 / max as f64)
                    }
                    _ => None,
                };
                json!({
                    "used_tokens": usage.used_tokens,
                    "max_tokens": usage.max_tokens,
                    "input_tokens": usage.input_tokens,
                    "output_tokens": usage.output_tokens,
                    "ratio": ratio,
                })
            });
            (status, entries, pending_permissions, error, usage)
        } else if cv.is_some() {
            ("loading", Vec::new(), Vec::new(), None, None)
        } else {
            ("idle", Vec::new(), Vec::new(), None, None)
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
            "model": model_json_value,
            "profile": profile_json_value,
            "thinking": thinking_json_value,
            "usage": usage,
        })
    }

    // ---------------------------------------------------------------------
    // Commands from the browser
    // ---------------------------------------------------------------------

    fn handle_command(&mut self, command: Value, cx: &mut Context<Self>) {
        let kind = command
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match kind.as_str() {
            "init" => {
                self.broadcast_meta(cx);
                self.broadcast_thread_list(cx);
            }
            "list_threads" => self.broadcast_thread_list(cx),
            "get_meta" => self.broadcast_meta(cx),
            "update_settings" => {
                if let Some(patch) = command.get("settings").cloned() {
                    self.update_settings(patch, cx);
                }
            }
            "new_thread" => {
                let paths = command.get("paths").and_then(Value::as_array).map(|paths| {
                    paths
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                });
                self.new_thread(paths, cx);
            }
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
                if let Some(thread_id) = command
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .and_then(parse_thread_id)
                {
                    self.cancel_thread(thread_id, cx);
                }
            }
            "authorize" => self.authorize(command, cx),
            "set_model" => self.set_model(command, cx),
            "set_thinking" => self.set_thinking(command, cx),
            "set_profile" => self.set_profile(command, cx),
            "rename_thread" => self.rename_thread(command, cx),
            "archive_thread" => self.archive_thread(command, cx),
            "browse_dir" => self.browse_dir(command, cx),
            "create_dir" => self.create_dir(command, cx),
            "rename_project" => self.rename_project(command, cx),
            "move_project" => self.move_project(command, cx),
            "remove_project" => self.remove_project(command, cx),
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

    fn new_thread(&mut self, paths: Option<Vec<String>>, cx: &mut Context<Self>) {
        let Some(handle) = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<MultiWorkspace>())
        else {
            self.broadcast(
                json!({"type": "error", "message": "没有可用的 Zed 窗口，请先在桌面端打开 Zed"}),
            );
            return;
        };

        let paths = paths.filter(|paths| !paths.is_empty());
        if let Some(paths) = &paths {
            for path in paths {
                let path = Path::new(path);
                if !path.is_absolute() {
                    self.broadcast(json!({
                        "type": "error",
                        "message": "项目路径必须是绝对路径",
                    }));
                    return;
                }
                if !path.exists()
                    && let Err(error) = std::fs::create_dir_all(path)
                {
                    self.broadcast(json!({
                        "type": "error",
                        "message": format!("无法创建项目目录 {}：{error}", path.display()),
                    }));
                    return;
                }
            }
        }

        if let Some(paths) = &paths {
            self.unhide_project_paths(paths, cx);
        }

        let server = cx.entity().downgrade();
        let started = handle.update(cx, |multi_workspace, window, cx| {
            let Some(paths) = paths.clone() else {
                // Start a persistent thread in the currently active project.
                let workspace = multi_workspace.workspace().clone();
                let root_paths = workspace.read(cx).root_paths(cx);
                if root_paths.is_empty() {
                    return Err("请先在桌面端打开一个项目，再新建对话".to_string());
                }
                cx.spawn_in(window, async move |_multi_workspace, cx| {
                    run_new_thread(workspace, server, cx).await;
                })
                .detach();
                return Ok(());
            };

            let path_list = PathList::new(&paths);
            let existing = multi_workspace
                .workspaces()
                .find(|workspace| {
                    let workspace = workspace.read(cx);
                    workspace.project().read(cx).is_local()
                        && PathList::new(&workspace.root_paths(cx)) == path_list
                })
                .cloned();
            if let Some(workspace) = existing {
                multi_workspace.activate(workspace.clone(), None, window, cx);
                cx.spawn_in(window, async move |_multi_workspace, cx| {
                    run_new_thread(workspace, server, cx).await;
                })
                .detach();
                return Ok(());
            }

            let open_task = multi_workspace.find_or_create_local_workspace(
                path_list,
                None,
                None,
                OpenMode::Activate,
                None,
                window,
                cx,
            );
            cx.spawn_in(window, async move |multi_workspace, cx| {
                let result: Result<()> = async {
                    let workspace = open_task.await?;
                    let workspace_for_activate = workspace.clone();
                    multi_workspace.update_in(cx, |multi_workspace, window, cx| {
                        multi_workspace.activate(workspace_for_activate, None, window, cx);
                    })?;
                    ensure_panel_for_workspace(&workspace, cx).await?;
                    start_persistent_thread_in_workspace(workspace, server.clone(), cx)?;
                    Ok(())
                }
                .await;
                if let Err(error) = result {
                    report_async_error(server, error, cx);
                }
            })
            .detach();
            Ok(())
        });
        match started {
            Ok(Ok(())) => {}
            Ok(Err(message)) => {
                self.broadcast(json!({"type": "error", "message": message}));
            }
            Err(_) => self.broadcast(
                json!({"type": "error", "message": "没有可用的 Zed 窗口，请先在桌面端打开 Zed"}),
            ),
        }
    }

    fn on_new_thread_ready(
        &mut self,
        thread_id: ThreadId,
        cv: Entity<ConversationView>,
        cx: &mut Context<Self>,
    ) {
        self.watch_conversation(thread_id, cv, cx);
        let snapshot = self.thread_snapshot(thread_id, cx);
        // `opened` tells the web UI to switch to this thread even when it is
        // an existing empty draft that was reused by `activate_new_thread`.
        self.broadcast(json!({"type": "thread", "thread": snapshot, "opened": true}));
        self.threads_dirty = true;
        self.schedule_flush(cx);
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
        let group_paths = if metadata.main_worktree_paths().is_empty() {
            PathList::new(metadata.folder_paths().paths())
        } else {
            PathList::new(metadata.main_worktree_paths().paths())
        };
        let agent: Agent = metadata.agent_id.clone().into();
        let work_dirs = Some(metadata.folder_paths().clone());
        let Some(workspace) = self.activate_workspace_for_paths(&group_paths, cx) else {
            // The thread's project is not loaded in any window yet. Opening the
            // thread into whichever project happens to be active would rebind
            // its metadata to that project, so open the owning project first
            // and load the thread there once it is ready.
            self.open_workspace_for_thread(
                group_paths,
                thread_id,
                agent,
                work_dirs,
                cx,
            );
            return Ok(None);
        };
        match self.load_thread_in_workspace(workspace, agent, thread_id, work_dirs, cx) {
            Some(cv) => {
                self.watch_conversation(thread_id, cv.clone(), cx);
                Ok(Some(cv))
            }
            None => bail!("请先在桌面端打开一个项目"),
        }
    }

    /// Activates the workspace that owns `paths`, when it is already loaded in
    /// some window, and returns it.
    fn activate_workspace_for_paths(
        &self,
        paths: &PathList,
        cx: &mut Context<Self>,
    ) -> Option<Entity<workspace::Workspace>> {
        let handle = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<MultiWorkspace>())?;
        handle
            .update(cx, |multi_workspace, window, cx| {
                let existing = multi_workspace
                    .workspaces()
                    .find(|workspace| {
                        let workspace = workspace.read(cx);
                        workspace.project().read(cx).is_local()
                            && &PathList::new(&workspace.root_paths(cx)) == paths
                    })
                    .cloned();
                if let Some(workspace) = existing.clone() {
                    multi_workspace.activate(workspace, None, window, cx);
                }
                existing
            })
            .ok()
            .flatten()
    }

    /// Loads `thread_id` into `workspace`'s agent panel, activating the
    /// workspace so the desktop view follows the web UI.
    fn load_thread_in_workspace(
        &self,
        workspace: Entity<workspace::Workspace>,
        agent: Agent,
        thread_id: ThreadId,
        work_dirs: Option<PathList>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ConversationView>> {
        let handle = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<MultiWorkspace>())?;
        handle
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.activate(workspace.clone(), None, window, cx);
                let panel = workspace.read(cx).panel::<AgentPanel>(cx).or_else(|| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.open_panel::<AgentPanel>(window, cx);
                    });
                    workspace.read(cx).panel::<AgentPanel>(cx)
                })?;
                panel.update(cx, |panel, cx| {
                    panel.load_persistent_agent_thread(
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
            })
            .ok()
            .flatten()
    }

    /// Opens the project owning a thread in the background, then loads the
    /// thread into it and reports the ready snapshot to the web UI.
    fn open_workspace_for_thread(
        &mut self,
        paths: PathList,
        thread_id: ThreadId,
        agent: Agent,
        work_dirs: Option<PathList>,
        cx: &mut Context<Self>,
    ) {
        let path_strings: Vec<String> = paths
            .paths()
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        self.unhide_project_paths(&path_strings, cx);
        let Some(handle) = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<MultiWorkspace>())
        else {
            return;
        };
        let server = cx.entity().downgrade();
        let _ = handle.update(cx, |multi_workspace, window, cx| {
            let open_task = multi_workspace.find_or_create_local_workspace(
                paths,
                None,
                None,
                OpenMode::Activate,
                None,
                window,
                cx,
            );
            cx.spawn_in(window, async move |multi_workspace, cx| {
                let result: Result<()> = async {
                    let workspace = open_task.await?;
                    let workspace_for_activate = workspace.clone();
                    multi_workspace.update_in(cx, |multi_workspace, window, cx| {
                        multi_workspace.activate(workspace_for_activate, None, window, cx);
                    })?;
                    ensure_panel_for_workspace(&workspace, cx).await?;
                    let cv = workspace.update_in(cx, |workspace, window, cx| {
                        let panel = workspace.panel::<AgentPanel>(cx)?;
                        panel.update(cx, |panel, cx| {
                            // Loading a panel for a newly opened project starts
                            // an empty new-draft slot; drop it when we are about
                            // to load a specific thread so the sidebar does not
                            // show an extra empty conversation.
                            if let Some(draft_id) = panel.empty_ephemeral_draft_thread_id(cx)
                                && draft_id != thread_id
                            {
                                panel.remove_thread_without_activating_draft(
                                    draft_id, window, cx,
                                );
                            }
                            panel.load_persistent_agent_thread(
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
                    })?
                    .context("无法在该项目中加载对话")?;
                    server.update(cx, |server, cx| {
                        server.watch_conversation(thread_id, cv, cx);
                        let snapshot = server.thread_snapshot(thread_id, cx);
                        server.broadcast(json!({"type": "thread", "thread": snapshot}));
                        server.mark_thread_dirty(thread_id, cx);
                        cx.notify();
                    })?;
                    Ok(())
                }
                .await;
                if let Err(error) = result {
                    report_async_error(server, error, cx);
                }
            })
            .detach();
        });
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

    fn native_thread_for(
        &mut self,
        thread_id: ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<Entity<agent::Thread>> {
        let cv = self.ensure_conversation(thread_id, cx).ok()??;
        cv.read(cx).as_native_thread(cx)
    }

    fn set_model(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(thread_id) = command
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(parse_thread_id)
        else {
            return;
        };
        let Some(provider) = command.get("provider").and_then(Value::as_str) else {
            return;
        };
        let Some(model_id) = command.get("model").and_then(Value::as_str) else {
            return;
        };
        let Some(native) = self.native_thread_for(thread_id, cx) else {
            return;
        };
        let selected = SelectedModel {
            provider: provider.to_string().into(),
            model: model_id.to_string().into(),
        };
        let model = LanguageModelRegistry::global(cx)
            .update(cx, |registry, cx| registry.select_model(&selected, cx));
        let Some(model) = model else {
            self.broadcast(json!({"type": "error", "message": "找不到所选模型"}));
            return;
        };
        native.update(cx, |thread, cx| thread.set_model(model, cx));
        self.mark_thread_dirty(thread_id, cx);
    }

    fn set_thinking(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(thread_id) = command
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(parse_thread_id)
        else {
            return;
        };
        let enabled = command
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let effort = command
            .get("effort")
            .and_then(Value::as_str)
            .map(str::to_string);
        let Some(native) = self.native_thread_for(thread_id, cx) else {
            return;
        };
        native.update(cx, |thread, cx| {
            thread.set_thinking_enabled(enabled, cx);
            thread.set_thinking_effort(effort, cx);
        });
        self.mark_thread_dirty(thread_id, cx);
    }

    fn set_profile(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(thread_id) = command
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(parse_thread_id)
        else {
            return;
        };
        let Some(profile_id) = command.get("profile_id").and_then(Value::as_str) else {
            return;
        };
        let Some(native) = self.native_thread_for(thread_id, cx) else {
            return;
        };
        let profile_id = AgentProfileId(profile_id.to_string().into());
        native.update(cx, |thread, cx| thread.set_profile(profile_id, cx));
        self.mark_thread_dirty(thread_id, cx);
    }

    fn rename_thread(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(thread_id) = command
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(parse_thread_id)
        else {
            return;
        };
        let Some(title) = command.get("title").and_then(Value::as_str) else {
            return;
        };
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return;
        };
        store.update(cx, |store, cx| {
            store.set_title_override(thread_id, title.into(), cx);
        });
        self.mark_thread_dirty(thread_id, cx);
    }

    fn archive_thread(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(thread_id) = command
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(parse_thread_id)
        else {
            return;
        };
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return;
        };
        store.update(cx, |store, cx| {
            store.archive(thread_id, None, cx);
        });
        self.watched_conversations.remove(&thread_id);
        self.watched_threads.remove(&thread_id);
        self.pending_sends.remove(&thread_id);
        self.threads_dirty = true;
        self.schedule_flush(cx);
    }

    fn save_project_state(&self, cx: &mut Context<Self>) {
        let Ok(json) = serde_json::to_string(&self.project_state) else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            if let Err(error) = kvp.write_kvp(PROJECT_STATE_KEY.to_string(), json).await {
                log::error!("failed to save Web UI project state: {error:#}");
            }
        })
        .detach();
    }

    fn unhide_project_paths(&mut self, paths: &[String], cx: &mut Context<Self>) {
        let key = paths.join("\n");
        if self.project_state.hidden.remove(&key) {
            self.save_project_state(cx);
            self.threads_dirty = true;
        }
    }

    fn browse_dir(&mut self, command: Value, _cx: &mut Context<Self>) {
        let requested = command
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        match list_directories(&requested) {
            Ok(listing) => self.broadcast(listing),
            Err(error) => self.broadcast(json!({
                "type": "dir_error",
                "path": requested,
                "message": format!("{error:#}"),
            })),
        }
    }

    fn create_dir(&mut self, command: Value, _cx: &mut Context<Self>) {
        let parent = command
            .get("parent")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let name = command
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if parent.is_empty() {
            self.broadcast(json!({"type": "dir_error", "message": "请先进入一个文件夹"}));
            return;
        }
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            self.broadcast(json!({"type": "dir_error", "message": "文件夹名称无效"}));
            return;
        }
        let target = Path::new(&parent).join(&name);
        if target.exists() {
            if !target.is_dir() {
                self.broadcast(json!({
                    "type": "dir_error",
                    "message": format!("已存在同名文件：{}", target.display()),
                }));
                return;
            }
        } else if let Err(error) = std::fs::create_dir(&target) {
            self.broadcast(json!({
                "type": "dir_error",
                "message": format!("无法创建文件夹：{error}"),
            }));
            return;
        }
        match dir_listing(&target) {
            Ok(listing) => self.broadcast(listing),
            Err(error) => self.broadcast(json!({
                "type": "dir_error",
                "message": format!("{error:#}"),
            })),
        }
    }

    fn rename_project(&mut self, command: Value, cx: &mut Context<Self>) {
        let paths = command_paths(&command);
        if paths.is_empty() {
            return;
        }
        let key = paths.join("\n");
        let name = command
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if name.is_empty() {
            self.project_state.names.remove(&key);
        } else {
            self.project_state.names.insert(key, name);
        }
        self.save_project_state(cx);
        self.threads_dirty = true;
        self.schedule_flush(cx);
    }

    fn move_project(&mut self, command: Value, cx: &mut Context<Self>) {
        let paths = command_paths(&command);
        if paths.is_empty() {
            return;
        }
        let key = paths.join("\n");
        let direction = command
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let groups = self.thread_groups(cx);
        let mut order: Vec<String> = groups
            .iter()
            .filter_map(|group| group.get("key").and_then(Value::as_str).map(String::from))
            .collect();
        let Some(index) = order.iter().position(|item| *item == key) else {
            return;
        };
        let swap_with = match direction {
            "up" => index.checked_sub(1),
            "down" => (index + 1 < order.len()).then_some(index + 1),
            _ => None,
        };
        if let Some(other) = swap_with {
            order.swap(index, other);
        }
        self.project_state.order = order;
        self.save_project_state(cx);
        self.threads_dirty = true;
        self.schedule_flush(cx);
    }

    /// Drops Web UI references to conversations belonging to `paths` so the
    /// project's workspace (and its file handles) can be released when the
    /// project is removed.
    fn forget_project_threads(&mut self, paths: &[String], cx: &mut Context<Self>) {
        let key = paths.join("\n");
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return;
        };
        let thread_ids: Vec<ThreadId> = store
            .read(cx)
            .entries()
            .filter(|meta| {
                let group_paths = if meta.main_worktree_paths().is_empty() {
                    meta.folder_paths()
                } else {
                    meta.main_worktree_paths()
                };
                let group_key = group_paths
                    .paths()
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                group_key == key
            })
            .map(|meta| meta.thread_id)
            .collect();
        for thread_id in thread_ids {
            self.watched_conversations.remove(&thread_id);
            self.watched_threads.remove(&thread_id);
            self.pending_sends.remove(&thread_id);
            self.dirty.remove(&thread_id);
        }
    }

    fn remove_project(&mut self, command: Value, cx: &mut Context<Self>) {
        let paths = command_paths(&command);
        if paths.is_empty() {
            return;
        }
        let key = paths.join("\n");
        let delete_dir = command.get("delete_dir").and_then(Value::as_bool);
        let dir = paths.first().map(PathBuf::from);
        if delete_dir.is_none()
            && let Some(dir) = dir.as_ref()
            && dir.is_dir()
            && directory_is_empty(dir)
        {
            self.broadcast(json!({
                "type": "project_remove_confirm",
                "paths": paths,
                "empty": true,
            }));
            return;
        }
        self.project_state.hidden.insert(key);
        self.save_project_state(cx);
        self.threads_dirty = true;
        self.schedule_flush(cx);
        self.forget_project_threads(&paths, cx);

        let path_list = PathList::new(&paths);
        let dir_for_task = dir.clone();
        let server = cx.entity().downgrade();
        let handle = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<MultiWorkspace>());
        if let Some(handle) = handle {
            let _ = handle.update(cx, |multi_workspace, window, cx| {
                let group_key = ProjectGroupKey::new(None, path_list);
                // Close every live workspace in the group, including ones that
                // are held but not pinned (Web UI threads can open projects in
                // the background). remove_project_group only closes pinned
                // workspaces, which left file handles open and made directory
                // deletion fail with os error 32.
                let workspaces: Vec<_> = multi_workspace
                    .workspaces()
                    .filter(|workspace| {
                        workspace.read(cx).project_group_key(cx) == group_key
                    })
                    .cloned()
                    .collect();
                let close_task = if workspaces.is_empty() {
                    multi_workspace.remove_project_group(&group_key, window, cx)
                } else {
                    multi_workspace.remove(
                        workspaces,
                        RemovalIntent::CloseProject,
                        window,
                        cx,
                    )
                };
                cx.spawn_in(window, async move |_multi_workspace, cx| {
                    // Wait for the workspace to close so its file watchers and
                    // project handles release the folder before deleting it.
                    let _ = close_task.await;
                    let mut error_message = None;
                    if delete_dir == Some(true)
                        && let Some(dir) = dir_for_task.as_ref()
                        && dir.is_dir()
                    {
                        if !directory_is_empty(dir) {
                            error_message = Some("文件夹不为空，已移除项目但未删除目录".to_string());
                        } else {
                            // Handles can take a moment to be released after
                            // the workspace closes, so retry briefly.
                            let mut last_error = None;
                            for attempt in 0..25 {
                                match std::fs::remove_dir(dir) {
                                    Ok(()) => {
                                        last_error = None;
                                        break;
                                    }
                                    Err(error) => {
                                        last_error = Some(error);
                                        if attempt < 24 {
                                            cx.background_executor()
                                                .timer(Duration::from_millis(100))
                                                .await;
                                        }
                                    }
                                }
                            }
                            if let Some(error) = last_error {
                                error_message = Some(format!("无法删除目录：{error}"));
                            }
                        }
                    }
                    let _ = server.update(cx, |server, cx| {
                        if let Some(message) = error_message {
                            server.broadcast(json!({"type": "error", "message": message}));
                        }
                        server.threads_dirty = true;
                        server.schedule_flush(cx);
                        cx.notify();
                    });
                })
                .detach();
            });
        } else if delete_dir == Some(true)
            && let Some(dir) = dir.as_ref()
            && dir.is_dir()
            && directory_is_empty(dir)
        {
            let _ = std::fs::remove_dir(dir);
        }
    }

    fn update_settings(&mut self, patch: Value, cx: &mut Context<Self>) {
        let patch = patch.clone();
        SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |content, _| {
            let Some(patch) = patch.as_object() else {
                return;
            };
            let agent = content.agent.get_or_insert_default();
            if let Some(value) = patch.get("web_ui_enabled").and_then(Value::as_bool) {
                agent.web_ui_enabled = Some(value);
            }
            if let Some(value) = patch.get("web_ui_port").and_then(Value::as_u64) {
                if (1..=65535).contains(&value) {
                    agent.web_ui_port = Some(value as u16);
                }
            }
            if let Some(value) = patch.get("web_ui_bind").and_then(Value::as_str) {
                let value = value.trim();
                if !value.is_empty() {
                    agent.web_ui_bind = Some(value.to_string());
                }
            }
            if let Some(value) = patch.get("web_ui_password").and_then(Value::as_str) {
                agent.web_ui_password = Some(value.trim().to_string());
            }
            if let Some(value) = patch.get("web_ui_allowlist").and_then(Value::as_str) {
                agent.web_ui_allowlist = Some(value.trim().to_string());
            }
            if let Some(value) = patch.get("default_profile").and_then(Value::as_str) {
                agent.default_profile = Some(value.to_string().into());
            }
            if let Some(value) = patch.get("default_model") {
                if value.is_null() {
                    agent.default_model = None;
                } else if let (Some(provider), Some(model)) = (
                    value.get("provider").and_then(Value::as_str),
                    value.get("model").and_then(Value::as_str),
                ) {
                    agent.default_model = Some(LanguageModelSelection {
                        provider: provider.to_string().into(),
                        model: model.to_string(),
                        enable_thinking: false,
                        effort: None,
                        speed: None,
                    });
                }
            }
            if let Some(value) = patch.get("auto_save_edits").and_then(Value::as_bool) {
                agent.auto_save_edits = Some(value);
            }
            if let Some(value) = patch.get("auto_keep_edits").and_then(Value::as_bool) {
                agent.auto_keep_edits = Some(value);
            }
            if let Some(value) = patch
                .get("auto_generate_thread_titles")
                .and_then(Value::as_bool)
            {
                agent.auto_generate_thread_titles = Some(value);
            }
            if let Some(value) = patch.get("show_turn_stats").and_then(Value::as_bool) {
                agent.show_turn_stats = Some(value);
            }
            if let Some(value) = patch.get("tool_permission_default").and_then(Value::as_str) {
                if let Ok(mode) =
                    serde_json::from_value::<ToolPermissionMode>(Value::String(value.to_string()))
                {
                    agent.tool_permissions.get_or_insert_default().default = Some(mode);
                }
            }
            if let Some(value) = patch.get("browser_cdp_url").and_then(Value::as_str) {
                agent.browser_cdp_url = Some(value.trim().to_string());
            }
            if let Some(value) = patch.get("quota_ai_parse").and_then(Value::as_bool) {
                agent.quota_ai_parse = Some(value);
            }
        });
    }
}

fn model_json(model: &LanguageModel) -> Value {
    let effort_levels: Vec<Value> = model
        .supported_effort_levels()
        .iter()
        .map(|level| {
            json!({
                "name": level.name.to_string(),
                "value": level.value.to_string(),
                "is_default": level.is_default,
            })
        })
        .collect();
    let supports_disabling_thinking = model.supports_disabling_thinking_at_effort(None)
        || model
            .supported_effort_levels()
            .iter()
            .any(|level| model.supports_disabling_thinking_at_effort(Some(level.value.as_ref())));
    json!({
        "provider": model.provider_id().0.to_string(),
        "id": model.id().0.to_string(),
        "name": model.name().0.to_string(),
        "supports_thinking": model.supports_thinking(),
        "supports_disabling_thinking": supports_disabling_thinking,
        "effort_levels": effort_levels,
    })
}

/// Ensures the workspace panel exists and starts a persistent conversation in it.
async fn run_new_thread(
    workspace: Entity<workspace::Workspace>,
    server: WeakEntity<WebUiServer>,
    cx: &mut AsyncWindowContext,
) {
    let result: Result<()> = async {
        ensure_panel_for_workspace(&workspace, cx).await?;
        start_persistent_thread_in_workspace(workspace, server.clone(), cx)?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        report_async_error(server, error, cx);
    }
}

/// Creates a persistent thread bound to `workspace`'s project and reports it
/// to the web UI. Empty drafts created here stay in the sidebar instead of
/// being discarded as ephemeral new-draft slots.
fn start_persistent_thread_in_workspace(
    workspace: Entity<workspace::Workspace>,
    server: WeakEntity<WebUiServer>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let Some(panel) = workspace.read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
    else {
        bail!("该项目尚未加载 AI 面板");
    };
    let work_dirs = workspace.read_with(cx, |workspace, cx| {
        PathList::new(&workspace.root_paths(cx))
    });
    if work_dirs.is_empty() {
        bail!("该项目没有可用的文件夹");
    }
    // Opening a fresh workspace loads its agent panel with an untouched
    // ephemeral new-draft thread. Promote that draft instead of creating a
    // second empty thread next to it.
    let existing_draft = panel.read_with(cx, |panel, cx| {
        panel.empty_ephemeral_draft_thread_id(cx)
    });
    let thread_id = if let Some(draft_id) = existing_draft {
        workspace.update_in(cx, |_workspace, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.load_persistent_agent_thread(
                    Agent::NativeAgent,
                    draft_id,
                    Some(work_dirs.clone()),
                    None,
                    false,
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
            });
        })?;
        draft_id
    } else {
        workspace.update_in(cx, |_workspace, window, cx| {
            panel.update(cx, |panel, cx| {
                let thread_id = panel.create_thread_with_options(
                    CreateThreadOptions {
                        title: None,
                        initial_content: None,
                        agent: Some(Agent::NativeAgent),
                        model: None,
                        work_dirs: Some(work_dirs.clone()),
                    },
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
                panel.load_persistent_agent_thread(
                    Agent::NativeAgent,
                    thread_id,
                    Some(work_dirs.clone()),
                    None,
                    false,
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
                thread_id
            })
        })?
    };
    ensure_thread_metadata(thread_id, &workspace, cx);
    let Some(cv) = panel.read_with(cx, |panel, cx| {
        panel.conversation_view_for_id(&thread_id, cx).cloned()
    }) else {
        bail!("无法在该项目新建对话");
    };
    server.update(cx, |server, cx| {
        server.on_new_thread_ready(thread_id, cv, cx);
    })?;
    Ok(())
}

/// Persists a metadata row for a freshly created thread right away so the
/// thread list includes it before the agent connection emits its first event.
fn ensure_thread_metadata(
    thread_id: ThreadId,
    workspace: &Entity<workspace::Workspace>,
    cx: &mut AsyncWindowContext,
) {
    let (worktree_paths, remote_connection) = workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        (
            project.worktree_paths(cx),
            project.remote_connection_options(cx).cloned(),
        )
    });
    let _ = cx.update(|_window, cx| {
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return;
        };
        if store.read(cx).entry(thread_id).is_some() {
            return;
        }
        let now = chrono::Utc::now();
        store.update(cx, |store, cx| {
            store.save(
                ThreadMetadata {
                    thread_id,
                    session_id: None,
                    agent_id: agent::ZED_AGENT_ID.clone(),
                    title: None,
                    title_override: None,
                    updated_at: now,
                    created_at: Some(now),
                    interacted_at: Some(now),
                    worktree_paths,
                    remote_connection,
                    archived: false,
                },
                cx,
            );
        });
    });
}

fn report_async_error(
    server: WeakEntity<WebUiServer>,
    error: anyhow::Error,
    cx: &mut AsyncWindowContext,
) {
    log::error!("Web UI operation failed: {error:#}");
    let message = format!("{error:#}");
    let _ = server.update(cx, |server, cx| {
        server.broadcast(json!({"type": "error", "message": message}));
        cx.notify();
    });
}

/// Loads the agent panel into a freshly opened workspace when it is missing.
async fn ensure_panel_for_workspace(
    workspace: &Entity<workspace::Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    if workspace.read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx).is_some()) {
        return Ok(());
    }
    let panel = AgentPanel::load(workspace.downgrade(), cx.clone()).await?;
    workspace.update_in(cx, |workspace, window, cx| {
        if workspace.panel::<AgentPanel>(cx).is_none() {
            workspace.add_panel(panel, window, cx);
        }
    })?;
    Ok(())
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

fn command_paths(command: &Value) -> Vec<String> {
    command
        .get("paths")
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn directory_is_empty(path: &Path) -> bool {
    std::fs::read_dir(path)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false)
}

fn dir_listing(path: &Path) -> Result<Value> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path)
        .with_context(|| format!("无法读取目录 {}", path.display()))?
    {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        entries.push(json!({
            "name": entry.file_name().to_string_lossy().to_string(),
            "path": entry.path().display().to_string(),
        }));
    }
    entries.sort_by(|a, b| {
        let a_name = a["name"].as_str().unwrap_or_default().to_lowercase();
        let b_name = b["name"].as_str().unwrap_or_default().to_lowercase();
        a_name.cmp(&b_name)
    });
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.display().to_string());
    Ok(json!({
        "type": "dir_listing",
        "path": path.display().to_string(),
        "parent": parent,
        "entries": entries,
    }))
}

fn list_directories(requested: &str) -> Result<Value> {
    if requested.is_empty() {
        #[cfg(target_os = "windows")]
        {
            let mut entries = Vec::new();
            for letter in b'A'..=b'Z' {
                let root = format!("{}:\\", letter as char);
                if Path::new(&root).is_dir() {
                    entries.push(json!({
                        "name": format!("{}:", letter as char),
                        "path": root,
                    }));
                }
            }
            return Ok(json!({
                "type": "dir_listing",
                "path": "",
                "parent": null,
                "entries": entries,
                "roots": true,
            }));
        }
        #[cfg(not(target_os = "windows"))]
        {
            return dir_listing(Path::new("/"));
        }
    }
    let path = Path::new(requested);
    if !path.is_dir() {
        bail!("目录不存在：{}", path.display());
    }
    dir_listing(path)
}

fn normalize_client_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

fn ip_matches_rule(rule: &str, ip: IpAddr) -> bool {
    let rule = rule.trim();
    if rule.is_empty() {
        return false;
    }
    if rule == "*" {
        return true;
    }
    if let Some(prefix) = rule.strip_suffix(".*") {
        let octets: Option<Vec<u8>> = prefix.split('.').map(|octet| octet.parse::<u8>().ok()).collect();
        if let (Some(octets), IpAddr::V4(v4)) = (octets, ip)
            && !octets.is_empty()
            && octets.len() <= 3
        {
            let value = v4.octets();
            return octets
                .iter()
                .enumerate()
                .all(|(index, octet)| value[index] == *octet);
        }
        return false;
    }
    if let Some((addr, prefix)) = rule.split_once('/') {
        let Ok(addr) = IpAddr::from_str(addr.trim()) else {
            return false;
        };
        let Ok(prefix) = prefix.trim().parse::<u32>() else {
            return false;
        };
        return match (normalize_client_ip(addr), ip) {
            (IpAddr::V4(network), IpAddr::V4(client)) if prefix <= 32 => {
                let mask = if prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - prefix)
                };
                (u32::from(network) & mask) == (u32::from(client) & mask)
            }
            (IpAddr::V6(network), IpAddr::V6(client)) if prefix <= 128 => {
                let mask = if prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - prefix)
                };
                (u128::from(network) & mask) == (u128::from(client) & mask)
            }
            _ => false,
        };
    }
    if let Some((start, end)) = rule.split_once('-') {
        let start = start.trim();
        let end = end.trim();
        let Ok(IpAddr::V4(start_v4)) = IpAddr::from_str(start) else {
            return false;
        };
        let end_v4 = if let Ok(IpAddr::V4(v4)) = IpAddr::from_str(end) {
            v4
        } else if let Ok(last) = end.parse::<u8>() {
            let s = start_v4.octets();
            Ipv4Addr::new(s[0], s[1], s[2], last)
        } else {
            return false;
        };
        if let IpAddr::V4(client) = ip {
            let start = u32::from(start_v4);
            let end = u32::from(end_v4);
            let client = u32::from(client);
            return client >= start.min(end) && client <= start.max(end);
        }
        return false;
    }
    match IpAddr::from_str(rule) {
        Ok(rule_ip) => normalize_client_ip(rule_ip) == ip,
        Err(_) => false,
    }
}

fn ip_allowed(allowlist: &str, ip: IpAddr) -> bool {
    let rules: Vec<&str> = allowlist
        .split(|c: char| c == ',' || c == ';' || c == '\n' || c == '\r' || c.is_whitespace())
        .map(str::trim)
        .filter(|rule| !rule.is_empty())
        .collect();
    if rules.is_empty() {
        return true;
    }
    let ip = normalize_client_ip(ip);
    rules.iter().any(|rule| ip_matches_rule(rule, ip))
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
    let mut stream = stream;

    let peer_ip = stream.peer_addr().ok().map(|addr| addr.ip());
    let allowed = peer_ip.is_none_or(|ip| ip_allowed(&state.allowlist.read(), ip));
    if !allowed {
        let ip = peer_ip.map(|ip| ip.to_string()).unwrap_or_default();
        log::info!("Web UI rejected connection from {ip}: not in allowlist");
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
        let body = format!("Forbidden: {ip} is not in the Web UI allowlist\n");
        let header = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes()).await;
        let _ = stream.write_all(body.as_bytes()).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
        return Ok(());
    }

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
    let mut drained = Vec::new();
    let mut chunk = [0u8; 2048];
    while !drained.windows(4).any(|window| window == b"\r\n\r\n") && drained.len() < 64 * 1024 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_matches_single_ip_range_and_c_segment() {
        let ip = |s: &str| IpAddr::from_str(s).unwrap();
        assert!(ip_allowed("", ip("192.168.1.10")));
        assert!(ip_allowed("10.0.0.1", ip("10.0.0.1")));
        assert!(!ip_allowed("10.0.0.1", ip("10.0.0.2")));
        assert!(ip_allowed("192.168.1.10-192.168.1.50", ip("192.168.1.10")));
        assert!(ip_allowed("192.168.1.10-192.168.1.50", ip("192.168.1.30")));
        assert!(!ip_allowed("192.168.1.10-192.168.1.50", ip("192.168.1.51")));
        assert!(ip_allowed("192.168.1.10-50", ip("192.168.1.50")));
        assert!(ip_allowed("192.168.1.*", ip("192.168.1.77")));
        assert!(!ip_allowed("192.168.1.*", ip("192.168.2.77")));
        assert!(ip_allowed("172.18.*", ip("172.18.155.242")));
        assert!(!ip_allowed("172.18.*", ip("172.19.0.1")));
        assert!(ip_allowed("10.*", ip("10.2.3.4")));
        assert!(ip_allowed("192.168.1.0/24", ip("192.168.1.200")));
        assert!(!ip_allowed("192.168.1.0/24", ip("192.168.2.1")));
        assert!(ip_allowed("10.0.0.1, 192.168.1.*\n172.16.0.1-172.16.0.9", ip("172.16.0.5")));
        assert!(!ip_allowed("10.0.0.1, 192.168.1.*", ip("172.16.0.5")));
        assert!(ip_allowed("*", ip("8.8.8.8")));
        assert!(ip_allowed("::1", ip("::1")));
        assert!(ip_allowed("192.168.1.10", ip("::ffff:192.168.1.10")));
    }
}

async fn handle_websocket(stream: TcpStream, state: Arc<SharedState>) -> Result<()> {
    use async_tungstenite::tungstenite::Message as WsMessage;

    let mut ws = async_tungstenite::tokio::accept_async(stream)
        .await
        .context("websocket handshake failed")?;

    let password_required = !state.password.read().is_empty();
    ws.send(WsMessage::Text(
        json!({"type": "hello", "password_required": password_required})
            .to_string()
            .into(),
    ))
    .await?;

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
        let accepted = {
            let configured = state.password.read();
            configured.is_empty() || password == configured.as_str()
        };
        if accepted {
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
