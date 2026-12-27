use anyhow::{Context as _, Result};
use gpui::{AppContext as _, AsyncApp, Entity};
use project::git_store::Repository;
use project::project_settings::ProjectSettings;
use project::{LocalProjectFlags, Project};
use prompt_store::{ProjectContext, WorktreeContext};
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use std::path::{Path, PathBuf};
use util::command::new_command;

use crate::NativeAgent;

/// Git worktree assigned to a subagent so parallel subagents don't collide on writes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentWorktree {
    /// Directory of the isolated worktree the subagent works in.
    pub worktree_path: PathBuf,
    /// Branch created for the subagent's changes.
    pub branch_name: String,
    /// Directory of the worktree the subagent's changes are merged back into.
    pub parent_worktree_path: PathBuf,
    /// Git binary used for worktree operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_binary: Option<PathBuf>,
}

/// A subagent worktree plus the project entities the subagent thread runs against.
pub struct PreparedSubagentWorktree {
    pub project: Entity<Project>,
    pub project_context: Entity<ProjectContext>,
    pub worktree: SubagentWorktree,
}

/// How merging a subagent's worktree changes back into the parent worktree went.
#[derive(Clone, Debug)]
pub enum SubagentWorktreeOutcome {
    NoChanges,
    Merged { summary: String },
    Conflict { files: Vec<String>, detail: String },
    Failed { detail: String },
}

impl SubagentWorktreeOutcome {
    pub fn describe(&self, worktree: &SubagentWorktree) -> String {
        let location = format!(
            "子智能体在独立 git worktree 中工作：{}（分支 {}）。",
            worktree.worktree_path.display(),
            worktree.branch_name
        );
        match self {
            Self::NoChanges => format!("{location}没有产生文件改动。"),
            Self::Merged { summary } => {
                if summary.is_empty() {
                    format!("{location}改动已自动提交并合并到主工作区。")
                } else {
                    format!("{location}改动已自动提交并合并到主工作区（{summary}）。")
                }
            }
            Self::Conflict { files, detail } => {
                let files = if files.is_empty() {
                    "（未知）".to_string()
                } else {
                    files.join(", ")
                };
                let detail = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" {detail}")
                };
                format!(
                    "{location}自动合并存在冲突，已中止合并。冲突文件：{files}。请在 worktree 中解决冲突，或让子智能体继续处理。{detail}"
                )
            }
            Self::Failed { detail } => format!("{location}自动合并失败：{detail}"),
        }
    }
}

/// Creates an isolated git worktree (and a project for it) for a new subagent.
///
/// Returns `Ok(None)` when the parent project isn't a local git repository, so the
/// subagent simply works in the parent's project.
pub async fn create_subagent_worktree(
    project: Entity<Project>,
    label: &str,
    cx: &mut AsyncApp,
) -> Result<Option<PreparedSubagentWorktree>> {
    let (is_local, repositories, worktree_directory) = cx.update(|cx| {
        let project_ref = project.read(cx);
        let repositories = project_ref
            .repositories(cx)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        (
            project_ref.is_local(),
            repositories,
            ProjectSettings::get_global(cx).git.worktree_directory.clone(),
        )
    });
    if !is_local || repositories.is_empty() {
        return Ok(None);
    }

    let repo = pick_repository(&project, &repositories, cx)?;
    let git_binary = repo
        .read_with(cx, |repo, cx| repo.git_binary_path(cx))
        .await
        .unwrap_or_else(|| PathBuf::from("git"));

    let short_id = uuid::Uuid::new_v4().simple().to_string();
    let short_id = &short_id[..8];
    let slug = slugify(label);
    let worktree_name = if slug.is_empty() {
        format!("subagent-{short_id}")
    } else {
        format!("subagent-{slug}-{short_id}")
    };
    let branch_name = format!("zed-{worktree_name}");
    let worktree_path = cx.update(|cx| {
        repo.read_with(cx, |repo, _| {
            repo.path_for_new_linked_worktree(&worktree_name, &worktree_directory)
        })
    })?;
    let parent_worktree_path =
        repo.read_with(cx, |repo, _| repo.work_directory_abs_path.to_path_buf());

    let receiver = cx.update(|cx| {
        repo.update(cx, |repo, _cx| {
            repo.create_worktree(
                git::repository::CreateWorktreeTarget::NewBranch {
                    branch_name: branch_name.clone(),
                    base_sha: None,
                },
                worktree_path.clone(),
            )
        })
    });
    receiver
        .await
        .context("worktree creation was canceled")??;

    let new_project = cx.update(|cx| -> Result<Entity<Project>> {
        let parent = project.read(cx);
        let node = parent
            .managed_resources()
            .cloned()
            .context("managed resources are unavailable")?;
        Ok(Project::local(
            parent.client(),
            node,
            parent.user_store(),
            parent.languages().clone(),
            parent.fs().clone(),
            parent.cli_environment(cx),
            LocalProjectFlags {
                init_worktree_trust: false,
                watch_global_configs: false,
            },
            cx,
        ))
    })?;

    let (worktree_entity, _) = new_project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(&worktree_path, true, cx)
        })
        .await?;

    if let Some(scan_complete) = worktree_entity.read_with(cx, |worktree, _| {
        worktree.as_local().map(|local| local.scan_complete())
    }) {
        scan_complete.await;
    }

    let root_name =
        worktree_entity.read_with(cx, |worktree, _| worktree.root_name_str().to_string());
    let abs_path = worktree_entity.read_with(cx, |worktree, _| worktree.abs_path().to_path_buf());
    let rules_task = cx.update(|cx| {
        NativeAgent::load_worktree_rules_file(worktree_entity.clone(), new_project.clone(), cx)
    });
    let rules_file = match rules_task {
        Some(task) => task.await.ok(),
        None => None,
    };
    let project_context = cx.update(|cx| {
        cx.new(|_| {
            ProjectContext::new(vec![WorktreeContext {
                root_name,
                abs_path: abs_path.into(),
                rules_file,
            }])
        })
    });

    Ok(Some(PreparedSubagentWorktree {
        project: new_project,
        project_context,
        worktree: SubagentWorktree {
            worktree_path,
            branch_name,
            parent_worktree_path,
            git_binary: Some(git_binary),
        },
    }))
}

/// Commits the subagent's worktree changes and merges them back into the parent worktree.
pub async fn finalize_subagent_worktree(
    worktree: &SubagentWorktree,
    label: &str,
    cx: &mut AsyncApp,
) -> SubagentWorktreeOutcome {
    let git_binary = worktree
        .git_binary
        .clone()
        .unwrap_or_else(|| PathBuf::from("git"));
    let worktree_path = worktree.worktree_path.clone();
    let parent_path = worktree.parent_worktree_path.clone();
    let branch = worktree.branch_name.clone();
    let label = label.to_string();

    cx.background_spawn(async move {
        finalize_inner(&git_binary, &worktree_path, &parent_path, &branch, &label).await
    })
    .await
}

async fn finalize_inner(
    git_binary: &Path,
    worktree_path: &Path,
    parent_path: &Path,
    branch: &str,
    label: &str,
) -> SubagentWorktreeOutcome {
    match run_git(git_binary, worktree_path, &["status", "--porcelain"]).await {
        Ok(status) => {
            if !status.trim().is_empty() {
                if let Err(error) = run_git(git_binary, worktree_path, &["add", "-A"]).await {
                    return SubagentWorktreeOutcome::Failed {
                        detail: format!("git add 失败：{error}"),
                    };
                }
                let message = format!("Subagent changes: {label}");
                if let Err(error) = commit_changes(git_binary, worktree_path, &message).await {
                    return SubagentWorktreeOutcome::Failed {
                        detail: format!("自动提交失败：{error}"),
                    };
                }
            }
        }
        Err(error) => {
            return SubagentWorktreeOutcome::Failed {
                detail: format!("git status 失败：{error}"),
            };
        }
    }

    let range = format!("HEAD..{branch}");
    let ahead = match run_git(git_binary, parent_path, &["rev-list", "--count", &range]).await {
        Ok(count) => count.trim().parse::<usize>().unwrap_or(0),
        Err(error) => {
            return SubagentWorktreeOutcome::Failed {
                detail: format!("检查分支提交失败：{error}"),
            };
        }
    };
    if ahead == 0 {
        return SubagentWorktreeOutcome::NoChanges;
    }

    match run_git(git_binary, parent_path, &["merge", "--no-edit", branch]).await {
        Ok(output) => {
            let summary = output
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            SubagentWorktreeOutcome::Merged { summary }
        }
        Err(error) => {
            let files = run_git(
                git_binary,
                parent_path,
                &["diff", "--name-only", "--diff-filter=U"],
            )
            .await
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();
            let _ = run_git(git_binary, parent_path, &["merge", "--abort"]).await;
            if files.is_empty() {
                SubagentWorktreeOutcome::Failed {
                    detail: error.to_string(),
                }
            } else {
                SubagentWorktreeOutcome::Conflict {
                    files,
                    detail: String::new(),
                }
            }
        }
    }
}

async fn commit_changes(git_binary: &Path, cwd: &Path, message: &str) -> Result<()> {
    match run_git(git_binary, cwd, &["commit", "-m", message]).await {
        Ok(_) => Ok(()),
        Err(error) => {
            let error = error.to_string();
            let identity_missing = error.contains("Please tell me who you are")
                || error.contains("Author identity unknown")
                || error.contains("unable to auto-detect email address")
                || error.contains("empty ident name");
            if !identity_missing {
                return Err(anyhow::anyhow!(error));
            }
            run_git(
                git_binary,
                cwd,
                &[
                    "-c",
                    "user.name=Zed Subagent",
                    "-c",
                    "user.email=subagent@zed.local",
                    "commit",
                    "-m",
                    message,
                ],
            )
            .await
            .map(|_| ())
        }
    }
}

async fn run_git(git_binary: &Path, cwd: &Path, args: &[&str]) -> Result<String> {
    let mut command = new_command(git_binary);
    command.current_dir(cwd);
    command.args(args);
    let output = command.output().await.context("failed to run git")?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        anyhow::bail!(if stderr.is_empty() { stdout } else { stderr })
    }
}

fn pick_repository(
    project: &Entity<Project>,
    repositories: &[Entity<Repository>],
    cx: &mut AsyncApp,
) -> Result<Entity<Repository>> {
    let visible_roots = cx.update(|cx| {
        project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect::<Vec<_>>()
    });
    let mut best: Option<(usize, Entity<Repository>)> = None;
    for repo in repositories {
        let work_dir = repo.read_with(cx, |repo, _| repo.work_directory_abs_path.to_path_buf());
        let depth = visible_roots
            .iter()
            .filter(|root| root.starts_with(&work_dir))
            .map(|root| root.components().count())
            .max();
        if let Some(depth) = depth
            && best
                .as_ref()
                .is_none_or(|(best_depth, _)| depth > *best_depth)
        {
            best = Some((depth, repo.clone()));
        }
    }
    best.map(|(_, repo)| repo)
        .or_else(|| repositories.first().cloned())
        .context("no git repository found in the project")
}

fn slugify(label: &str) -> String {
    let mut slug = String::new();
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 24 {
            break;
        }
    }
    slug.trim_matches('-').to_string()
}
