# Zed-zh

Zed 的简体中文定制分支，面向**内网 / 离线环境**的 AI IDE。基于 [ReachForStar/zed-ZH_CN](https://github.com/ReachForStar/zed-ZH_CN)（Zed 1.33.0 汉化版）二次定制。

## 功能特性

### 界面

- 顶部菜单栏常驻显示，标题栏单行布局。
- 侧边栏顶部常驻「开始新对话」按钮（等同当前项目 `+`），项目组 `+` 按钮常显。
- 终端停靠到右侧栏下方；没有打开文件时 AI 面板自动拓宽。
- 新增 `Trae Dark` 暗色主题。

### 离线 / 内网

- 移除登录与账号体系、遥测、自动更新（含「检查更新」「发行说明」菜单）。
- 移除外部链接与反馈入口、ACP 注册表刷新。
- 扩展面板仅保留本地导入（从本地目录安装扩展），不访问扩展市场；`auto_install_extensions` 默认为空。
- 语言服务器与 Node 下载可开关：`global_lsp_settings.allow_binary_download` 默认 `true`（与上游一致，从 GitHub Releases / npm 仓库 / nodejs.org 下载）；受限内网可设为 `false` 完全禁止自动下载，并配置 `lsp.<server>.binary.path` 指向本地服务器。
- 模型通过 OpenAI 兼容接口配置，不依赖 Zed 官方账号。

### AI 与智能体

- `agent.auto_save_edits`（默认 `true`）：AI 改完文件自动保存。
- `agent.auto_keep_edits`（默认 `true`）：回合结束时自动保留 AI 的文件修改，不弹出「全部拒绝 / 全部保留」审核卡片。
- 重写自动压缩提示词；压缩结果为空时自动重试（换简短提示词、关闭思考）并用思考内容兜底。
- 内置 `总指挥`（`orchestrator`）agent profile，支持 `agent.profiles.<id>.instructions` 自定义指令并注入系统提示词；总指挥自动判断是否派发子智能体。
- 默认 profile 启用 `ask_user`：智能体需要用户决策时在对话中弹出选项/输入框卡片，回答后继续工作。
- 思考期间输入的消息会排队并合并为一条，每条排队消息可单独选择投递方式：**引导**（默认，在下一步把消息注入当前回合继续执行，不打断智能体）、**结束后发送**（等当前回合自然完成后作为新回合发送）、**立刻发送**（中断当前生成立即发送）；`/reload` 重载规则、技能与 MCP 设置。
- 打开或切换新项目时，若该项目没有可恢复的对话，会自动创建一个新对话；侧边栏空项目下的占位文本改为「新对话」按钮，点击直接在该项目开始新对话。
- `spawn_agent` 子智能体默认使用 Write 角色，可并行派发；左侧会话列表当前对话下方以文件树显示子智能体（默认折叠只显示最近一个，可展开、点击打开、可停止）。
- 后台子智能体：`spawn_agent` 默认 `background: true`，立即返回 `session_id`，父线程继续工作或结束回合；子智能体完成时向父线程发送 `[子智能体完成通知]` 并唤醒父线程汇总。需要同步等待时传 `background: false`。
- 独立 git worktree 隔离：每个新子智能体在独立 worktree（分支 `zed-subagent-<slug>-<8hex>`，位于 `git.worktree_directory` 下）中工作；完成时自动提交并尝试合并回主工作区，冲突时中止合并并在通知中给出 worktree 路径、分支与冲突文件。`agent.subagent_worktree_isolation`（默认 `true`）可关闭。
- 原生 `browser` 工具（CDP）：内置浏览器工具直接连接本机以 `--remote-debugging-port=9222` 启动的 Edge/Chrome（端点由 `agent.browser_cdp_url` 配置，默认 `http://127.0.0.1:9222`，Chromium 136+ 需使用独立的 `--user-data-dir`），支持列页面、开/关标签页、导航、页面快照、点击、输入、按键、执行 JS、截图与等待，无需额外安装 MCP 服务器。
- 用量与额度：本地账本记录每次模型请求的输入/输出/缓存 tokens 与请求数，按「今日 / 近 7 天 / 本次会话」与模型汇总（存于 Zed 数据目录 `usage_ledger.json`，保留 60 天）。「设置 → AI → 额度管理」页面自动扫描当前已配置的提供方，每个提供方单独设置额度查询地址与可选令牌（`agent.provider_quotas.<provider_id>`，接口 URL 或页面 URL 均可），点击「查询额度」（HTTP 直连）或「通过 CDP 查询」（在已登录的浏览器标签页内请求/解析，自动携带登录 Cookie）；CDP 查询会依次尝试页面 JSON 接口、渲染文本解析与 AI 解析，开启「AI 解析」（`agent.quota_ai_parse`，默认开）时首次查询由模型生成纯函数解析脚本并在校验后固化保存（`provider_quotas.<id>.script`），后续直接复用脚本。响应按通用格式解析（JSON 窗口/余额字段、`limits`+`today` 网关格式、`x-ratelimit-*` 响应头、429/503 的 `Retry-After`），结果缓存 60 秒。
- CDP 服务器：设置 → AI →「CDP 服务器」可编辑 `agent.browser_cdp_url`（默认 `http://127.0.0.1:9222`）并测试连接，供内置 `browser` 工具与 CDP 额度查询共用。
- 内置 Web UI：需先在桌面端「设置 → 网络」中开启（`agent.web_ui_enabled`，默认关闭）；开启后在 `http://<本机局域网 IP>:8642`（`agent.web_ui_port`，默认 `8642`；`agent.web_ui_bind` 默认 `"0.0.0.0"`）提供网页版对话界面，同一局域网内的手机 / 电脑用浏览器打开即可使用，访问密钥在「设置 → 网络」中配置（`agent.web_ui_password`），并可在 Web UI 设置页「访问控制」或桌面「设置 → 网络」中配置 IP 白名单（`agent.web_ui_allowlist`，支持单个 IP、IP 范围、C 段如 `192.168.1.*` / `192.168.1.0/24`，留空允许所有，非白名单连接返回 403）。界面尽量还原桌面端：侧栏按项目分组显示对话（项目名与相对时间、运行状态点、分组折叠记忆；项目右侧 `…` 菜单支持在项目开始新会话、重命名、上移 / 下移、移除——空目录会询问是否同时删除目录，桌面浏览器在项目上右键呼出同一菜单）；侧栏左上角 `+` 打开网盘风格文件夹选择器（面包屑路径、文件夹列表、选择文件夹 / 新建文件夹 / 取消，新建后自动进入），选择文件夹即打开该项目并新建持久化对话；底部「新对话」可选择绑定到已有项目，或新建项目（输入文件夹路径，不存在时自动创建），新对话会持久保留在对应项目下；对话区支持流式回复、工具调用与思考过程折叠、上下文压缩分隔、权限确认、停止生成；输入框下方提供 Profile、模型、思考强度选择与上下文用量环；顶栏齿轮进入设置页，可切换配色主题（深色 / 浅色 rgb(235, 235, 236) / 跟随系统），设置访问白名单、Agent 默认模型 / Profile / 自动保存与自动保留等开关、工具默认权限、CDP 地址与 AI 解析额度，并查看可用提供方与模型。登录后全部数据经一条 WebSocket 长连接实时传输，断线自动重连；页面内嵌、不访问外网，手机与电脑自适应。
- 补全汉化：@ 菜单、输入框占位符、工具权限页、子智能体卡片等。

### 继承自汉化分支

- 70 个模块的简体中文界面（`crates/zed_i18n`，默认 `zh-CN`，可切换 `en`）。
- 大文件保护（`max_file_size` 默认 512 MiB，超过阈值按纯文本打开）。
- 上下文压缩后条目回收、`fs_watcher` 健康检查、表格与 SQLite/CSV 预览内联设置面板等。

## 下载与安装

发布产物见 [Releases](../../releases) 页面，由 GitHub Actions 在推送代码后自动构建发布。

| 平台 | 产物 | 说明 |
| --- | --- | --- |
| Linux x86_64 | `zed-zh-linux-x86_64.tar.gz` | 含 `zed-editor` 与 `zed` CLI，解压后运行 `./zed-editor`，或把 `zed` 放入 `PATH` |
| Windows x86_64 | `zed-zh-windows-x86_64.zip` | 绿色版（免安装）：含 `zed.exe` 与 `cli.exe`，解压后运行 `zed.exe` |

> 构建使用 `--release` + `.cargo/bundle-config.toml`（`opt-level = "z"`、thin LTO、`--icf=safe`）并 strip 调试信息。

### 模型配置

在 `~/.config/zed/settings.json` 的 `language_models.openai_compatible` 中配置 API Key 与模型列表（不要提交到仓库）：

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

API Key 建议通过环境变量注入。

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
| `global_lsp_settings.allow_binary_download` | `true` | 是否允许自动下载语言服务器与 Node；`false` 禁止外网下载 |
| `agent.browser_cdp_url` | `"http://127.0.0.1:9222"` | 原生 `browser` 工具连接的 CDP 端点 |
| `agent.provider_quotas` | `{}` | 按提供方 id 配置的额度查询地址、令牌与固化解析脚本（在「额度管理」页编辑） |
| `agent.quota_ai_parse` | `true` | CDP 查询是否允许用模型解析页面并固化解析脚本 |
| `agent.quota_parser_model` | `null` | 生成额度解析脚本的模型，留空跟随默认模型 |
| `agent.web_ui_enabled` | `false` | 是否启用内置 Web UI（在 设置 → 网络 中开启） |
| `agent.web_ui_port` | `8642` | Web UI 监听端口（设置 → 网络） |
| `agent.web_ui_bind` | `"0.0.0.0"` | Web UI 绑定地址，`"127.0.0.1"` 仅本机可访问（设置 → 网络） |
| `agent.web_ui_password` | — | Web UI 访问密钥（设置 → 网络，登录页「请输入密钥」） |
| `agent.web_ui_allowlist` | `""` | Web UI 访问白名单：单个 IP / IP 范围 / C 段，逗号或换行分隔；留空允许所有（Web UI 设置页或 设置 → 网络） |

## 从源码构建

### GitHub Actions 自动构建与发布（推荐）

推送到 `main` 后由 [`.github/workflows/release.yml`](.github/workflows/release.yml) 在 GitHub 托管 runner 上自动编译、打包并发布：

- **触发**：push 到 `main`；或手动 `gh workflow run release.yml --ref main`（`-f version=v1.2.0` 指定版本，`-f dry_run=true` 只构建不发布）。提交信息带 `[skip ci]` 可跳过。
- **Linux x86_64**（`ubuntu-22.04` 原生，clang-18，glibc 2.35 基线）：`--release` 构建后 `llvm-objcopy --strip-unneeded`，打包 `zed-zh-linux-x86_64.tar.gz`（`zed-editor` + `zed`）。
- **Windows x86_64**（同一环境用 `cargo-xwin` 交叉编译）：下载 gpui 预编译 D3D11 着色器到 `GPUI_SHADERS_DIR`，给 `livekit-rust-sdks` 的 `jsep.h` 打 `PeerContext` 补丁，打包 `zed-zh-windows-x86_64.zip`（`zed.exe` + `cli.exe`）。
- **发布**：两个构建成功后创建下一个补丁版本的标签与 Release（最新标签 `v1.1.2` → `v1.1.3`），正文取 `RELEASE_NOTES.md` 对应 `## vX.Y.Z` 小节，缺失时列出上次发布以来的提交。
- 构建设置 `CARGO_PROFILE_RELEASE_DEBUG=0`；缓存只缓存 `~/.cargo` 与 `~/.cache/cargo-xwin`（不缓存 `target/`）。4 核 16 GB runner 冷构建约 1～2 小时。

### 本地构建（备用）

环境要求：Rust 1.100.0（`rust-toolchain.toml` 固定）；Linux 依赖见 [Linux 构建指南](./docs/src/development/linux.md)；改 locale 后先单独编译 `zed_i18n`，改 `assets/settings/default.json` 后 `touch crates/assets/src/assets.rs crates/settings/src/settings.rs`。

Linux（发布构建）：

```bash
export PATH=$HOME/.cargo/bin:$PATH CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_BUILD_JOBS=8
cargo --config .cargo/bundle-config.toml build --release --package cli
cargo --config .cargo/bundle-config.toml rustc --release --package zed --bin zed -- \
  -C llvm-args=-addrsig -C link-arg=-fuse-ld=lld -C link-arg=-Wl,--icf=safe
llvm-objcopy --strip-unneeded target/release/zed ~/libexec/zed-editor
llvm-objcopy --strip-unneeded target/release/cli ~/bin/zed
tar -czf zed-zh-linux-x86_64.tar.gz -C ~/libexec zed-editor -C ~/bin zed
```

Windows（在 WSL / Linux 上交叉编译，绿色版 zip）：

```bash
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
# cargo-xwin 下载的 MSVC STL 要求 Clang 19+（Ubuntu 22.04 可从 apt.llvm.org 安装 clang-19 / lld-19 / llvm-19）
sudo apt install clang lld llvm

# D3D11 着色器需 fxc.exe 预编译；交叉编译时下载 gpui 仓库对应摘要的预编译产物
mkdir -p ~/gpui-shaders-d3d11 && cd ~/gpui-shaders-d3d11
gh release download shaders-d3d11-db270063d381 --repo zed-industries/gpui --pattern "gpui-shaders-windows-d3d11.tar.gz*"
tar -xzf gpui-shaders-windows-d3d11.tar.gz

# livekit-rust-sdks 的 jsep.h 把 PeerContext 前向声明为 class，MSVC 链接会报符号未定义，改为 struct
sed -i 's/^class PeerContext;/struct PeerContext;/' ~/.cargo/git/checkouts/livekit-rust-sdks-*/fbda05e/webrtc-sys/include/livekit/jsep.h

cd ~/zed
GPUI_SHADERS_DIR=$HOME/gpui-shaders-d3d11 cargo --config .cargo/bundle-config.toml xwin \
  build --release --target x86_64-pc-windows-msvc -p zed -p cli
cd target/x86_64-pc-windows-msvc/release && zip -9 zed-zh-windows-x86_64.zip zed.exe cli.exe conpty.dll x64/OpenConsole.exe
```

`GPUI_SHADERS_DIR` 的摘要需与 `gpui_renderer_d3d11` 的 `src/shaders.hlsl` 一致；不一致时构建脚本会报出期望摘要，到 [zed-industries/gpui releases](https://github.com/zed-industries/gpui/releases) 找 `shaders-d3d11-<摘要前 12 位>`。交叉编译不会自动安装 ConPTY（`crates/zed/build.rs` 的 `install_conpty` 只在 Windows 本机构建时执行），发布包由 CI 从 [microsoft/terminal](https://github.com/microsoft/terminal/releases) 下载 `Microsoft.Windows.Console.ConPTY` 包并把 `conpty.dll` 与 `x64/OpenConsole.exe` 放进 `zed.exe` 同目录；缺少它们时 Zed 会回退到系统自带 ConPTY（日志 `Using Windows API for pseudoconsole`），终端输出会被整屏重绘覆盖、拿不到完整滚动历史。

## 汉化

汉化通过 `crates/zed_i18n` 实现，覆盖 **70 个模块**，`en` 与 `zh-CN` 各 4184 键，`python3 scripts/i18n/check-missing-keys.py` 0 问题。默认 `zh-CN`，可在设置里切 English 或写 `"ui_language": "en"`。

```
crates/zed_i18n/locales/
├── en/            # 英文（上游原始文本）
├── zh-CN/         # 简体中文翻译（70 个 .toml 文件）
├── en.toml
└── zh-CN.toml
```

补全或修正 key 时保持 `en/` 与 `zh-CN/` 键集合一致，运行 `python3 scripts/i18n/check-missing-keys.py` 校验后提交。

## 与上游的关系

代码基线为上游 `zed-industries/zed` 的 `main`（Zed 1.33.0，基线提交 `ea378e1a69`），并包含 [ReachForStar/zed-ZH_CN](https://github.com/ReachForStar/zed-ZH_CN) 的汉化与 fork 特性。`upstream` remote 仅作参考，不向上游推送分支或开 PR。

## 许可证

Zed 源代码主要采用 GPL-3.0-or-later 许可，标注部分采用 Apache-2.0。第三方依赖许可信息见 `script/licenses/zed-licenses.toml`。
