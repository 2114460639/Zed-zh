---
title: README（本仓库对外说明）
type: entity
tags: [readme, docs, i18n, release, fork]
created: 2026-11-29
updated: 2026-12-28
status: active
---

# README（本仓库对外说明）

## 定义

根目录 `README.md` 是 Zed-zh 对用户与贡献者的唯一对外说明，覆盖功能特性、下载安装（含「未签名」说明）、模型配置、设置项、从源码构建（Linux 原生 + Windows 交叉编译）、汉化体系、与上游关系、常见问题、反馈入口、贡献者与许可证。2026-12-28 按 Zed-zh 当前实现重构：删除继承自汉化分支的三平台安装包 / 自动更新 / 反馈表单等已不适用内容。

## 结构（2026-12-28 定稿）

1. 简介：基于 ReachForStar/zed-ZH_CN（Zed 1.33.0）的离线/内网 AI IDE 定制
2. 功能特性：界面 / 离线内网 / AI 与智能体（auto_save_edits、auto_keep_edits、总指挥、子智能体树、后台子智能体、worktree 隔离）/ 继承自汉化分支
3. 下载与安装：Releases 产物表、v1.0.0 范围说明、「未签名」是什么意思、模型配置
4. 设置项：ui_language、agent.default_profile、agent.auto_save_edits、agent.auto_keep_edits、agent.subagent_worktree_isolation、agent.tool_permissions.default、git.worktree_directory
5. 从源码构建：环境要求、Linux 原生构建、Windows 交叉编译（cargo-xwin）、打包脚本
6. 汉化：70 模块、en/zh-CN 各 4122 键、静态引用 3961 键、默认 zh-CN、翻译文件结构、参与翻译
7. 与上游的关系：上游 1.33.0 基线 ea378e1a69 + ReachForStar 汉化与 fork 特性；单提交快照 + 定制提交；不向上游推送
8. 常见问题：未签名、残留英文、审核卡片、子智能体冲突、自动更新、完全离线
9. 反馈与讨论（本仓库 Issues）、贡献者、许可证、关键词

## 要点与易错点

- **默认语言是中文**：`crates/zed_i18n` 的 `DEFAULT_LOCALE` 为 `zh-CN`，`zed_i18n::init()` 启动即 `set_locale("zh-CN")`；`ui_language` 默认 `zh-CN`，设 `"en"` 才切英文。
- **键数量口径**：2026-12-28 实测 `python3 scripts/i18n/check-missing-keys.py` 报「静态引用 3961 / en 4122 / zh-CN 4122，问题 0 项」，70 个分片；写死数字前先跑该脚本。
- **发布产物**：当前只有 v1.0.0 的 Linux x86_64 tar.gz（tag `v1.0.0` 指向初始快照提交 `eee4675`，不含后续总指挥/子智能体/worktree/auto_keep_edits 提交）；Windows 交叉编译产物待发布后补充。
- **自动更新已移除**：继承自汉化分支的「deb 自动更新反复下载」「更新说明空白」等 FAQ 已不适用于 Zed-zh，README 不再包含。
- **「未签名」说明**：无代码签名证书 → Windows SmartScreen「未知发布者」→ 更多信息 → 仍要运行；macOS 右键打开或 `xattr -dr com.apple.quarantine`。
- **继承文档**：`docs/wiki/concepts/fork-release-publishing.md`、`fork-upstream-sync.md` 与 `docs/wiki/entities/github-wiki.md` 继承自 ReachForStar/zed-ZH_CN，描述原仓库的 CI/发布/合并流程，不适用于 Zed-zh。

## 校验方法

- **相对链接**：正则抽 `](target)`，跳过 `http(s)://`、`#`、`mailto:`，逐条查工作区路径存在。
- **锚点**：按 GitHub 规则生成 slug（小写、去标点、空格换 `-`、保留中文），与所有标题比对。
- 行尾：Git 存储 LF。
