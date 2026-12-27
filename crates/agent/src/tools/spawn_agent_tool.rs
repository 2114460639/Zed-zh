use acp_thread::{SUBAGENT_SESSION_INFO_META_KEY, SubagentSessionInfo};
use agent_client_protocol::v2::schema as acp_v2;
use anyhow::Result;
use gpui::{App, SharedString, Task};
use language_model::LanguageModelToolResultContent;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use std::rc::Rc;
use std::sync::Arc;
use util::ResultExt as _;

use acp_thread::AgentModelId;

use crate::{
    AgentTool, SubagentWorktree, SubagentWorktreeOutcome, ThreadEnvironment, ToolCallEventStream,
    ToolInput, finalize_subagent_worktree,
};

/// Spawn a sub-agent for a well-scoped task.
///
/// ### Designing delegated subtasks
/// - An agent does not see your conversation history. Include all relevant context (file paths, requirements, constraints) in the message.
/// - Subtasks must be concrete, well-defined, and self-contained.
/// - Delegated subtasks must materially advance the main task.
/// - Do not duplicate work between your work and delegated subtasks.
/// - Do not use this tool for tasks you could accomplish directly with one or two tool calls. For example, don't ask the agent to read a single file and return the contents, you can do this yourself.
/// - When you delegate work, focus on coordinating and synthesizing results instead of duplicating the same work yourself.
/// - Avoid issuing multiple delegate calls for the same unresolved subproblem unless the new delegated task is genuinely different and necessary.
/// - Narrow the delegated ask to the concrete output you need next.
/// - For code-edit subtasks, decompose work so each delegated task has a disjoint write set.
/// - When sending a follow-up using an existing agent session_id, the agent already has the context from the previous turn. Send only a short, direct message. Do NOT repeat the original task or context.
///
/// ### Parallel delegation patterns
/// - Run multiple independent information-seeking subtasks in parallel when you have distinct questions that can be answered independently.
/// - Split implementation into disjoint codebase slices and spawn multiple agents for them in parallel when the write scopes do not overlap.
/// - When a plan has multiple independent steps, prefer delegating those steps in parallel rather than serializing them unnecessarily.
/// - Reuse the returned session_id when you want to follow up on the same delegated subproblem instead of creating a duplicate session.
///
/// ### Model selection
/// - When the user requests a particular model or asks you to choose based on cost or capability, call `list_agents_and_models` first, then pass the exact `models[].id` from the native Zed agent entry (`is_native: true`) in `model`.
/// - Omit `model` to use the user's configured subagent model, or the parent model when no subagent model is configured.
/// - Do not silently choose a different model when an explicit model is unavailable unless the user allowed fallback.
/// - A resumed session keeps its existing model, so `model` cannot be combined with `session_id`.
///
/// ### Background execution
/// - By default the subagent runs in the background: this call returns immediately with a `session_id` and the parent keeps working.
/// - When the subagent finishes, the parent receives a message starting with `[子智能体完成通知]` (subagent completion notice) containing the subagent's final message and, when worktree isolation is active, how its changes were merged back.
/// - Wait for those notices before synthesizing results, or pass `background: false` to wait for the subagent's result synchronously.
///
/// ### Worktree isolation
/// - When the project is a local git repository, each new subagent works in its own git worktree (on a dedicated branch based on the current HEAD), so parallel subagents don't collide on writes.
/// - Uncommitted changes in the parent worktree are not visible to the subagent.
/// - When the subagent finishes, its changes are committed automatically and merged back into the parent worktree. If the merge conflicts, the merge is aborted and the notice names the worktree, branch, and conflicting files.
///
/// ### Output
/// - You will receive only the agent's final message as output.
/// - Successful calls return a session_id that you can use for follow-up messages.
/// - Error results may also include a session_id if a session was already created.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct SpawnAgentToolInput {
    /// Short label displayed in the UI while the agent runs (e.g., "Researching alternatives")
    pub label: String,
    /// The prompt for the agent. For new sessions, include full context needed for the task. For follow-ups (with session_id), you can rely on the agent already having the previous message.
    pub message: String,
    /// Session ID of an existing agent session to continue instead of creating a new one. Omit to create a new agent.
    #[serde(default, deserialize_with = "deserialize_session_id")]
    pub session_id: Option<acp_v2::SessionId>,
    /// Optional model override. Pass the exact `models[].id` returned for the
    /// native Zed agent (`is_native: true`) by `list_agents_and_models`.
    /// Omit to preserve default behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Whether to run the subagent in the background. Defaults to true: the call returns immediately and the parent is notified when the subagent finishes. Set to false to wait for the subagent's result before continuing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
}

fn deserialize_session_id<'de, D>(deserializer: D) -> Result<Option<acp_v2::SessionId>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(value) = Option::<serde_json::Value>::deserialize(deserializer)? else {
        return Ok(None);
    };

    if value
        .as_str()
        .is_some_and(|session_id| session_id.trim().is_empty())
    {
        return Ok(None);
    }

    serde_json::from_value(value)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
#[serde(rename_all = "snake_case")]
pub enum SpawnAgentToolOutput {
    Success {
        session_id: acp_v2::SessionId,
        output: String,
        session_info: SubagentSessionInfo,
    },
    Background {
        session_id: acp_v2::SessionId,
        message: String,
        session_info: SubagentSessionInfo,
    },
    Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[serde(default)]
        session_id: Option<acp_v2::SessionId>,
        error: String,
        session_info: Option<SubagentSessionInfo>,
    },
}

impl From<SpawnAgentToolOutput> for LanguageModelToolResultContent {
    fn from(output: SpawnAgentToolOutput) -> Self {
        match output {
            SpawnAgentToolOutput::Success {
                session_id,
                output,
                session_info: _, // Don't show this to the model
            } => serde_json::to_string(
                &serde_json::json!({ "session_id": session_id, "output": output }),
            )
            .unwrap_or_else(|e| format!("Failed to serialize spawn_agent output: {e}"))
            .into(),
            SpawnAgentToolOutput::Background {
                session_id,
                message,
                session_info: _, // Don't show this to the model
            } => serde_json::to_string(&serde_json::json!({
                "session_id": session_id,
                "status": "running_in_background",
                "message": message,
            }))
            .unwrap_or_else(|e| format!("Failed to serialize spawn_agent output: {e}"))
            .into(),
            SpawnAgentToolOutput::Error {
                session_id,
                error,
                session_info: _, // Don't show this to the model
            } => serde_json::to_string(
                &serde_json::json!({ "session_id": session_id, "error": error }),
            )
            .unwrap_or_else(|e| format!("Failed to serialize spawn_agent output: {e}"))
            .into(),
        }
    }
}

fn subagent_completion_notification(
    label: &str,
    session_id: &acp_v2::SessionId,
    result: &Result<String>,
    worktree: Option<&SubagentWorktree>,
    worktree_outcome: Option<&SubagentWorktreeOutcome>,
) -> String {
    let mut notification = match result {
        Ok(output) => format!(
            "[子智能体完成通知]\n子智能体「{label}」已完成（session_id: {session_id}）。\n\n结果：\n{output}"
        ),
        Err(error) => format!(
            "[子智能体完成通知]\n子智能体「{label}」执行失败（session_id: {session_id}）。\n\n错误：{error}"
        ),
    };
    if let (Some(worktree), Some(outcome)) = (worktree, worktree_outcome) {
        notification.push_str(&format!("\n\n[工作区] {}", outcome.describe(worktree)));
    }
    notification
}

/// Tool that spawns an agent thread to work on a task.
pub struct SpawnAgentTool {
    environment: Rc<dyn ThreadEnvironment>,
}

impl SpawnAgentTool {
    pub fn new(environment: Rc<dyn ThreadEnvironment>) -> Self {
        Self { environment }
    }
}

impl AgentTool for SpawnAgentTool {
    type Input = SpawnAgentToolInput;
    type Output = SpawnAgentToolOutput;

    const NAME: &'static str = "spawn_agent";

    fn kind() -> acp_v2::ToolKind {
        acp_v2::ToolKind::Other
    }

    fn initial_title(
        &self,
        input: Result<Self::Input, serde_json::Value>,
        _cx: &mut App,
    ) -> SharedString {
        match input {
            Ok(i) => i.label.into(),
            Err(value) => value
                .get("label")
                .and_then(|v| v.as_str())
                .map(|s| SharedString::from(s.to_owned()))
                .unwrap_or_else(|| "Spawning agent".into()),
        }
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<Self::Output, Self::Output>> {
        cx.spawn(async move |cx| {
            let input = input
                .recv()
                .await
                .map_err(|e| SpawnAgentToolOutput::Error {
                    session_id: None,
                    error: e.to_string(),
                    session_info: None,
                })?;

            let SpawnAgentToolInput {
                label,
                message,
                session_id,
                model,
                background,
            } = input;
            let background = background.unwrap_or(true);

            let prepared_worktree = if session_id.is_none() {
                match self.environment.prepare_subagent_worktree(&label, cx).await {
                    Ok(worktree) => worktree,
                    Err(error) => {
                        log::warn!("Failed to prepare subagent worktree: {error:#}");
                        None
                    }
                }
            } else {
                None
            };

            let (subagent, mut session_info) = cx.update(|cx| {
                let subagent = match (session_id, model) {
                    (Some(_), Some(_)) => Err(anyhow::anyhow!(
                        "model cannot be changed when resuming a subagent session"
                    )),
                    (Some(session_id), None) => self.environment.resume_subagent(session_id, cx),
                    (None, model) => self.environment.create_subagent_in_worktree(
                        label.clone(),
                        model.map(AgentModelId::from),
                        prepared_worktree,
                        cx,
                    ),
                };
                let subagent = subagent.map_err(|err| SpawnAgentToolOutput::Error {
                    session_id: None,
                    error: err.to_string(),
                    session_info: None,
                })?;
                let session_info = SubagentSessionInfo {
                    session_id: subagent.id(),
                    message_start_index: subagent.num_entries(cx),
                    message_end_index: None,
                    background,
                };

                event_stream.update_fields(|update| {
                    update.meta(acp_v2::Meta::from_iter([(
                        SUBAGENT_SESSION_INFO_META_KEY.into(),
                        serde_json::json!(&session_info),
                    )]))
                });

                Ok((subagent, session_info))
            })?;

            if background {
                let environment = self.environment.clone();
                let label_for_task = label.clone();
                let session_info_for_task = session_info.clone();
                cx.spawn(async move |cx| {
                    let send_result = subagent.send(message, cx).await;
                    let status = if send_result.is_ok() {
                        "completed"
                    } else {
                        "error"
                    };
                    telemetry::event!(
                        "Subagent Completed",
                        subagent_session = session_info_for_task.session_id.to_string(),
                        status,
                    );
                    let worktree = cx.update(|cx| subagent.worktree(cx));
                    let worktree_outcome = match &worktree {
                        Some(worktree) => {
                            Some(finalize_subagent_worktree(worktree, &label_for_task, cx).await)
                        }
                        None => None,
                    };
                    let notification = subagent_completion_notification(
                        &label_for_task,
                        &session_info_for_task.session_id,
                        &send_result,
                        worktree.as_ref(),
                        worktree_outcome.as_ref(),
                    );
                    environment
                        .notify_subagent_completed(notification, cx)
                        .await
                        .log_err();
                })
                .detach();

                let message = format!(
                    "Subagent \"{label}\" was started in the background (session_id: {}). It is running now; you will receive a completion notice message when it finishes. Continue with other work or end your turn and wait for the notice.",
                    session_info.session_id
                );
                let meta = Some(acp_v2::Meta::from_iter([(
                    SUBAGENT_SESSION_INFO_META_KEY.into(),
                    serde_json::json!(&session_info),
                )]));
                event_stream.update_fields(|update| {
                    let update = update.content(vec![message.clone().into()]);
                    match meta {
                        Some(meta) => update.meta(meta),
                        None => update,
                    }
                });
                return Ok(SpawnAgentToolOutput::Background {
                    session_id: session_info.session_id.clone(),
                    message,
                    session_info,
                });
            }

            let send_result = subagent.send(message, cx).await;

            let status = if send_result.is_ok() {
                "completed"
            } else {
                "error"
            };
            telemetry::event!(
                "Subagent Completed",
                subagent_session = session_info.session_id.to_string(),
                status,
            );

            session_info.message_end_index =
                cx.update(|cx| Some(subagent.num_entries(cx).saturating_sub(1)));

            let worktree = cx.update(|cx| subagent.worktree(cx));
            let worktree_outcome = match &worktree {
                Some(worktree) => Some(finalize_subagent_worktree(worktree, &label, cx).await),
                None => None,
            };
            let worktree_note = worktree
                .as_ref()
                .zip(worktree_outcome.as_ref())
                .map(|(worktree, outcome)| outcome.describe(worktree));

            let meta = Some(acp_v2::Meta::from_iter([(
                SUBAGENT_SESSION_INFO_META_KEY.into(),
                serde_json::json!(&session_info),
            )]));

            let (output, result) = match send_result {
                Ok(output) => {
                    let output = match &worktree_note {
                        Some(note) => format!("{output}\n\n[工作区] {note}"),
                        None => output,
                    };
                    (
                        output.clone(),
                        Ok(SpawnAgentToolOutput::Success {
                            session_id: session_info.session_id.clone(),
                            session_info,
                            output,
                        }),
                    )
                }
                Err(e) => {
                    let error = e.to_string();
                    let error = match &worktree_note {
                        Some(note) => format!("{error}\n\n[工作区] {note}"),
                        None => error,
                    };
                    (
                        error.clone(),
                        Err(SpawnAgentToolOutput::Error {
                            session_id: Some(session_info.session_id.clone()),
                            error,
                            session_info: Some(session_info),
                        }),
                    )
                }
            };
            event_stream.update_fields(|update| {
                let update = update.content(vec![output.into()]);
                match meta {
                    Some(meta) => update.meta(meta),
                    None => update,
                }
            });
            result
        })
    }

    fn replay(
        &self,
        _input: Self::Input,
        output: Self::Output,
        event_stream: ToolCallEventStream,
        _cx: &mut App,
    ) -> Result<()> {
        let (content, session_info) = match output {
            SpawnAgentToolOutput::Success {
                output,
                session_info,
                ..
            } => (output.into(), Some(session_info)),
            SpawnAgentToolOutput::Background {
                message,
                session_info,
                ..
            } => (message.into(), Some(session_info)),
            SpawnAgentToolOutput::Error {
                error,
                session_info,
                ..
            } => (error.into(), session_info),
        };

        let meta = session_info.map(|session_info| {
            acp_v2::Meta::from_iter([(
                SUBAGENT_SESSION_INFO_META_KEY.into(),
                serde_json::json!(&session_info),
            )])
        });
        event_stream.update_fields(|update| {
            let update = update.content(vec![content]);
            match meta {
                Some(meta) => update.meta(meta),
                None => update,
            }
        });

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_ids_preserve_legacy_tool_json() -> Result<(), serde_json::Error> {
        let session_id = "  session/雪:\"quoted\"\\opaque  ";
        let input_json = json!({
            "label": "label",
            "message": "message",
            "session_id": session_id,
        });
        let input: SpawnAgentToolInput = serde_json::from_value(input_json.clone())?;
        assert_eq!(
            input.session_id.as_ref().map(|id| id.0.as_ref()),
            Some(session_id)
        );
        assert_eq!(serde_json::to_value(input)?, input_json);

        let output_json = json!({
            "session_id": session_id,
            "error": "failed after session creation",
            "session_info": null,
        });
        let output: SpawnAgentToolOutput = serde_json::from_value(output_json.clone())?;
        assert_eq!(serde_json::to_value(output)?, output_json);
        Ok(())
    }

    #[test]
    fn deserializes_blank_session_id_as_absent() {
        for session_id in [json!(null), json!(""), json!("   ")] {
            let input: SpawnAgentToolInput = serde_json::from_value(json!({
                "label": "label",
                "message": "message",
                "session_id": session_id,
            }))
            .unwrap();

            assert!(input.session_id.is_none());
        }

        let input: SpawnAgentToolInput = serde_json::from_value(json!({
            "label": "label",
            "message": "message",
        }))
        .unwrap();
        assert!(input.session_id.is_none());

        let input: SpawnAgentToolInput = serde_json::from_value(json!({
            "label": "label",
            "message": "message",
            "session_id": "existing-session",
        }))
        .unwrap();
        assert_eq!(input.session_id.unwrap().to_string(), "existing-session");
    }
}
