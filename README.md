# Zed-zh

Zed 的简体中文定制分支，面向**内网 / 离线环境**的 AI IDE。基于 [ReachForStar/zed-ZH_CN](https://github.com/ReachForStar/zed-ZH_CN)（Zed 1.33.0 简体中文汉化版）二次定制，在保留汉化与原有 fork 特性的基础上，重点改造了界面、离线可用性、AI 智能体协作与文件修改审核流程。

## 功能特性

### 界面

- 顶部菜单栏常驻显示，标题栏单行布局。
- 侧边栏顶部常驻「开始新对话」按钮（等同当前项目 `+`），项目组 `+` 按钮常显。
- 终端停靠到右侧栏下方；没有打开文件时 AI 面板自动拓宽。
- 新增 `Trae Dark` 暗色主题。

### 离线 / 内网

- 移除登录与账号体系、遥测、自动更新（含「检查更新」「发行说明」菜单）。
- 移除外部链接与反馈入口、ACP 注册表刷新。
- 扩展面板仅保留本地导入（从本地目录安装扩展），不访问扩展市场。
- 模型通过 OpenAI 兼容接口配置，不依赖 Zed 官方账号。

### AI 与智能体

- `agent.auto_save_edits`（默认 `true`）：AI 改完文件自动保存。
- `agent.auto_keep_edits`（默认 `true`）：回合结束时自动保留 AI 的文件修改，不再弹出「全部拒绝 / 全部保留」审核卡片。
- 重写自动压缩提示词，压缩后保留关键上下文。
- 内置 `总指挥`（`orchestrator`）agent profile，支持 `agent.profiles.<id>.instructions` 自定义指令并注入系统提示词；总指挥会自动判断是否需要派发子智能体，无需用户手动要求。
- `spawn_agent` 子智能体默认使用 Write 角色，可并行派发；左侧会话列表当前对话下方以文件树形式显示子智能体（默认折叠只显示最近一个，可展开全部、按层级缩进、点击打开、可停止）。
- 后台子智能体：`spawn_agent` 默认 `background: true`，立即返回 `session_id`，父线程继续工作或结束回合；子智能体完成时向父线程发送 `[子智能体完成通知]`（含结果与合并情况）并唤醒父线程继续汇总。需要同步等待时传 `background: false`。
- 独立 git worktree 隔离：本地 git 仓库中，每个新子智能体在独立 git worktree（基于当前 HEAD 的独立分支 `zed-subagent-<slug>-<8hex>`，位于 `git.worktree_directory` 下）中工作，避免并行写冲突；完成时自动提交并尝试合并回主工作区，冲突时中止合并并在通知中给出 worktree 路径、分支与冲突文件。可通过 `agent.subagent_worktree_isolation`（默认 `true`）关闭。
- 补全汉化：@ 菜单、输入框占位符、工具权限页、子智能体卡片等。

### 继承自汉化分支

- 70 个模块的简体中文界面（`crates/zed_i18n`，默认 `zh-CN`，可切换 `en`）。
- 大文件保护（`max_file_size` 默认 512 MiB，超过阈值按纯文本打开）。
- 智能体 `/reload` 内置命令、上下文压缩后条目回收、`fs_watcher` 健康检查、表格与 SQLite/CSV 预览内联设置面板等。

## 下载与安装

发布产物见 [Releases](../../releases) 页面，由 GitHub Actions 在推送代码后自动构建并发布（见「从源码构建 → GitHub Actions 自动构建与发布」）。

| 平台 | 产物 | 说明 |
| --- | --- | --- |
| Linux x86_64 | `zed-zh-linux-x86_64.tar.gz` | 含 `zed-editor` 与 `zed` CLI，解压后运行 `./zed-editor`，或把 `zed` 放入 `PATH` |
| Windows x86_64 | `zed-zh-windows-x86_64.zip` | 绿色版（免安装）：含 `zed.exe` 与 `cli.exe`，解压后运行 `zed.exe`；也可按下文「Windows 交叉编译」自行构建 |

> 发布产物使用 `--release` + `.cargo/bundle-config.toml`（`opt-level = "z"`、thin LTO、`--icf=safe`）构建并 strip 调试信息，体积比日常开发用的 `release-fast` 小很多。Windows 版为绿色版，不提供安装器。

### 「未签名」是什么意思

本仓库的构建产物**没有购买代码签名证书**，因此操作系统不会验证发布者身份：

- **Windows**：首次运行 `zed.exe` 时 SmartScreen 可能提示「Windows 已保护你的电脑 / 未知发布者」，点击「更多信息 → 仍要运行」即可；也可右键文件 → 属性 → 解除锁定。
- **macOS**：首次打开可能被 Gatekeeper 拦截，右键选择「打开」，或执行 `xattr -dr com.apple.quarantine /Applications/Zed.app`。
- 代码签名需要向受信任的证书颁发机构购买证书并对二进制签名，个人/内网分发通常省略这一步；内网使用可自行用企业证书签名或加入白名单。

### 模型配置

在 `~/.config/zed/settings.json` 的 `language_models.openai_compatible` 中配置自己的 API Key 与模型列表（不要提交到仓库）：

```json
{
  "language_models": {
    "openai_compatible": {
      "your-provider": {
        "api_url": "https://your-endpoint/v1",
        "available_models": [
          { "name": "your-model", "max_tokens": 128000, "max_output_tokens": 8192 }
        ]
      }
    }
  }
}
```

API Key 建议通过环境变量注入，不要写进仓库文件。

## 设置项

| 设置 | 默认值 | 说明 |
| --- | --- | --- |
| `ui_language` | `"zh-CN"` | 界面语言，`"en"` 切回英文 |
| `agent.default_profile` | `"write"` | 默认 agent profile；设为 `"orchestrator"` 启用总指挥 |
| `agent.auto_save_edits` | `true` | AI 改完文件自动保存 |
| `agent.auto_keep_edits` | `true` | 回合结束自动保留 AI 文件修改 |
| `agent.subagent_worktree_isolation` | `true` | 子智能体使用独立 git worktree |
| `agent.tool_permissions.default` | `"confirm"` | 工具权限默认策略，可设为 `"allow"` 免确认 |
| `git.worktree_directory` | `"../worktrees"` | 子智能体 worktree 存放目录（相对仓库上级目录） |

## 从源码构建

### GitHub Actions 自动构建与发布（推荐）

推送到 `main` 后由 [`.github/workflows/release.yml`](.github/workflows/release.yml) 在 GitHub 托管 runner 上自动完成编译、打包与发布，本地不需要编译：

1. **push 到 `main`** 自动触发；也可以在 Actions 页面手动 `Run workflow`（`gh workflow run release.yml --ref main`）。提交信息带 `[skip ci]` 时 GitHub 会跳过本次运行。
2. 两个 job 并行构建（均为 `ubuntu-22.04`，4 核 16 GB，冷构建约 1～2 小时）：
   - **Linux x86_64**：原生构建（clang-18，glibc 2.35 基线，兼容 Debian 12+ / Ubuntu 22.04+），`llvm-objcopy --strip-unneeded` 后打包 `zed-zh-linux-x86_64.tar.gz`（`zed-editor` + `zed`）。
   - **Windows x86_64**：同一环境用 `cargo-xwin` 交叉编译（下载 gpui 预编译 D3D11 着色器到 `GPUI_SHADERS_DIR`，并给 `livekit-rust-sdks` 的 `jsep.h` 打 `PeerContext` 补丁），打包绿色版 `zed-zh-windows-x86_64.zip`（`zed.exe` + `cli.exe`）。
3. 两个构建都成功后，`release` job 自动创建**下一个补丁版本**的标签与 GitHub Release（例：最新标签 `v1.1.2` → 发布 `v1.1.3`，标题 `Zed-zh v1.1.3`），上传上述两个产物并标记 Latest。
4. 发布说明优先取 `RELEASE_NOTES.md` 中对应版本的 `## vX.Y.Z` 小节；没有对应小节时自动列出上次发布以来的提交。**发新版本前在 `RELEASE_NOTES.md` 顶部写好 `## vX.Y.Z` 小节即可。**
5. 手动指定版本：`gh workflow run release.yml --ref main -f version=v1.2.0`；只验证构建不发布：加 `-f dry_run=true`。
6. 查看进度：`gh run watch` 或仓库 Actions 页面。构建缓存只缓存 Cargo 依赖（`~/.cargo`）与 `cargo-xwin` 的 MSVC 头文件，不缓存 `target/`（超过 GitHub 10 GB 缓存上限）；构建时设置 `CARGO_PROFILE_RELEASE_DEBUG=0` 降低磁盘与链接内存占用。

> 继承自上游 / 汉化分支的三平台安装包流水线（`.deb`、Inno Setup 安装器、`.dmg`、`remote-server` 包）与 `verify_version` 上游版本校验已不再使用；对应的 `script/bundle-*` 脚本仍保留在仓库中。

### 本地构建（备用）

CI 构建慢或需要临时验证时可在本机构建。环境要求：

- Rust 1.100.0（`rust-toolchain.toml` 固定，`rustup` 会自动安装）
- Linux 构建依赖见 [Linux 构建指南](./docs/src/development/linux.md)
- 修改 locale 后需先单独编译 `zed_i18n`；修改 `assets/settings/default.json` 后需 `touch crates/assets/src/assets.rs crates/settings/src/settings.rs`

#### Linux 原生构建

```bash
export PATH=$HOME/.cargo/bin:$PATH
export CARGO_NET_GIT_FETCH_WITH_CLI=true
export CARGO_BUILD_JOBS=8
cd ~/zed
cargo build --profile release-fast -p zed -p cli
```

产物在 `target/release-fast/zed` 与 `target/release-fast/cli`。安装示例：

```bash
llvm-objcopy --strip-unneeded target/release-fast/zed ~/libexec/zed-editor
llvm-objcopy --strip-debug --discard-all target/release-fast/cli ~/bin/zed
```

#### 发布构建（体积更小）

日常开发用 `release-fast`（编译快，但带完整调试信息，二进制较大）；发布给用户时用 `--release` + `.cargo/bundle-config.toml`（`opt-level = "z"`、thin LTO、`--icf=safe`），再 strip 调试信息：

```bash
# Linux
cargo --config .cargo/bundle-config.toml build --release --package cli
cargo --config .cargo/bundle-config.toml rustc --release --package zed --bin zed -- \
  -C llvm-args=-addrsig -C link-arg=-fuse-ld=lld -C link-arg=-Wl,--icf=safe
llvm-objcopy --strip-unneeded target/release/zed ~/libexec/zed-editor
llvm-objcopy --strip-debug --discard-all target/release/cli ~/bin/zed
tar -czf zed-zh-linux-x86_64.tar.gz -C ~/libexec zed-editor -C ~/bin zed

# Windows（交叉编译，绿色版 zip）
GPUI_SHADERS_DIR=$HOME/gpui-shaders-d3d11 cargo --config .cargo/bundle-config.toml xwin \
  build --release --target x86_64-pc-windows-msvc -p zed -p cli
cd target/x86_64-pc-windows-msvc/release && zip -9 zed-zh-windows-x86_64.zip zed.exe cli.exe
```

#### Windows 交叉编译（WSL / Linux 主机）

```bash
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
sudo apt install clang lld llvm

# D3D11 着色器需用 Windows 的 fxc.exe 预编译；交叉编译时从 gpui 仓库下载对应摘要的预编译产物
mkdir -p ~/gpui-shaders-d3d11 && cd ~/gpui-shaders-d3d11
gh release download shaders-d3d11-db270063d381 --repo zed-industries/gpui --pattern "gpui-shaders-windows-d3d11.tar.gz*"
tar -xzf gpui-shaders-windows-d3d11.tar.gz

cd ~/zed
GPUI_SHADERS_DIR=$HOME/gpui-shaders-d3d11 cargo xwin build --profile release-fast --target x86_64-pc-windows-msvc -p zed -p cli
```

`GPUI_SHADERS_DIR` 的摘要需与 `gpui_renderer_d3d11` 的 `src/shaders.hlsl` 一致；不一致时构建脚本会报出期望的摘要，按提示到 [zed-industries/gpui releases](https://github.com/zed-industries/gpui/releases) 找 `shaders-d3d11-<摘要前 12 位>` 的产物。

若链接时报 `livekit_ffi::NativeCreateSdpObserver` 等符号未定义，是 `livekit-rust-sdks` 的 `webrtc-sys/include/livekit/jsep.h` 把 `PeerContext` 前向声明为 `class`（cxxbridge 生成的是 `struct`，MSVC 名字修饰不同）导致的，改成 `struct PeerContext;` 后重新构建：

```bash
sed -i 's/^class PeerContext;/struct PeerContext;/' ~/.cargo/git/checkouts/livekit-rust-sdks-*/fbda05e/webrtc-sys/include/livekit/jsep.h
rm -rf target/x86_64-pc-windows-msvc/release-fast/build/webrtc-sys*
```

产物为 `target/x86_64-pc-windows-msvc/release-fast/zed.exe` 与 `cli.exe`。交叉编译时不会自动下载 ConPTY（`conpty.dll` / `OpenConsole.exe`）；Windows 11 自带 ConPTY，Windows 10 如需完整终端支持，请把这两个文件放到 `zed.exe` 同目录。

#### 打包脚本（参考）

本仓库自动发布直接打 tar.gz / zip（见上文「GitHub Actions 自动构建与发布」）；下列继承自上游的脚本保留在仓库中，但不再由发布流水线调用：

- Linux：`script/bundle-linux`、`script/bundle-linux-deb`
- Windows：`script/bundle-windows.ps1`（Inno Setup 安装器，需在 Windows 上运行）
- macOS：`script/bundle-mac`

## 汉化

汉化通过 `crates/zed_i18n` 实现，当前覆盖 **70 个模块**，`en` 与 `zh-CN` 各 4122 键，代码静态引用 3961 键，`python3 scripts/i18n/check-missing-keys.py` 0 问题。

- 默认语言为简体中文（`ui_language` 默认 `zh-CN`），无需额外配置；改用英文在设置界面「语言」下拉选择 English，或写 `"ui_language": "en"`。
- 翻译文件结构：

```
crates/zed_i18n/locales/
├── en/            # 英文（上游原始文本）
├── zh-CN/         # 简体中文翻译（70 个 .toml 文件）
├── en.toml
└── zh-CN.toml
```

- 参与翻译：在 `crates/zed_i18n/locales/zh-CN/` 找到对应模块 `.toml`，补全或修正 key（`en/` 与 `zh-CN/` 键集合必须一致），运行 `python3 scripts/i18n/check-missing-keys.py` 校验后提交。批量替换流程见 [汉化口径与批量替换工作流](docs/wiki/concepts/i18n-localization-workflow.md)。

## 与上游的关系

- 代码基线为上游 `zed-industries/zed` 的 `main`（Zed 1.33.0，基线提交 `ea378e1a69`），并包含 [ReachForStar/zed-ZH_CN](https://github.com/ReachForStar/zed-ZH_CN) 的汉化与 fork 特性。
- 本仓库为单提交快照 + 定制提交，`upstream` remote 仅用于参考，不向上游推送分支或开 PR。
- 当前未启用周期性上游合并流程；如需同步上游，可参考 [fork 同步 upstream 的合并模式](docs/wiki/concepts/fork-upstream-sync.md)（该文档继承自汉化分支，部分流程说明针对原仓库）。

## 常见问题

**「未签名」是什么意思？**
见上文「未签名是什么意思」：没有代码签名证书，Windows SmartScreen 提示未知发布者时点「更多信息 → 仍要运行」。

**界面里仍有英文？**
未翻译的 key 会回退为英文原文，这是增量汉化的预期行为；可在本仓库提 issue 注明界面位置与原文。

**AI 改完文件后还弹出「全部拒绝 / 全部保留」审核卡片？**
确认 `agent.auto_keep_edits` 为 `true`（默认），或检查用户设置是否覆盖为 `false`。

**子智能体合并冲突怎么办？**
冲突时自动中止合并，并在 `[子智能体完成通知]` 中给出 worktree 路径、分支名与冲突文件列表；可进入该 worktree 手动解决后合并，或让总指挥处理。不需要隔离时把 `agent.subagent_worktree_isolation` 设为 `false`。

**自动更新去哪了？**
本分支已移除自动更新与「检查更新」「发行说明」菜单，升级请重新下载发布产物或从源码构建。

**如何完全离线使用？**
模型指向内网 OpenAI 兼容服务；扩展通过本地导入；登录、遥测、更新与外部链接均已移除。

## 反馈与讨论

- 缺陷、功能建议与翻译问题：在本仓库 [Issues](https://github.com/2114460639/Zed-zh/issues) 提交。

## 贡献者

- **薇小笙（2114460639）**：Zed-zh 定制维护（界面、离线化、AI 智能体、子智能体与 worktree 隔离、Windows 交叉编译等）。
- 汉化与部分 fork 特性来自 [ReachForStar/zed-ZH_CN](https://github.com/ReachForStar/zed-ZH_CN)：**ReachForStar**（简体中文汉化、发布流程与安装包、上游同步）、**red_blackTree**（`script/bundle-linux` 不打包 `libstdc++`）、**Azusa-mikan（林梓橙）**（DEB 运行时依赖建议）。

## 许可证

Zed 源代码主要采用 GPL-3.0-or-later 许可，标注部分采用 Apache-2.0。第三方依赖许可信息见 `script/licenses/zed-licenses.toml`。

## 关键词 / Keywords

**中文**
Zed 汉化、Zed 汉化版、Zed 中文、Zed 中文版、Zed 简体中文、Zed 中文设置、Zed 中文教程、Zed 改中文、Zed 语言设置、Zed 界面汉化、代码编辑器汉化、中文代码编辑器、中文 AI 编辑器、编辑器国际化、i18n 中文翻译、Zed 翻译补丁、高性能编辑器中文、协作编辑器汉化、离线 AI IDE、内网 AI IDE

**English**
Zed Chinese localization, Zed zh-CN, Zed Simplified Chinese, Zed Chinese translation, Zed language pack, Zed i18n, Zed localization patch, Zed editor Chinese, Chinese code editor, Chinese AI code editor, Rust editor internationalization, GPUI i18n, Zed UI translation, how to change Zed to Chinese, offline AI IDE, air-gapped AI IDE

**相关技术 / Related**
Zed, Zed editor, Rust, GPUI, rust-i18n, i18n, internationalization, localization, 国际化, 本地化, 多语言, multi-language, code editor, 代码编辑器, AI editor, collaborative editing, 协作编辑
