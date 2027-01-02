# Zed-zh 发布说明

## v1.2.2

Web UI 访问控制与项目管理增强：新增 IP 白名单、网盘风格文件夹选择器打开新项目、项目 `…` 菜单与桌面端悬停显示。

### 新增 / 改进

- **Web UI 访问白名单**：支持单个 IP（`192.168.1.10`）、IP 范围（`192.168.1.10-192.168.1.50` 或 `192.168.1.10-50`）、C 段（`192.168.1.*` / `192.168.1.0/24`），逗号或换行分隔；留空允许所有。不在白名单的连接直接返回 403，已登录的连接不受影响。可在 Web UI 设置页「访问控制」或桌面端「设置 → 网络」中配置（`agent.web_ui_allowlist`）。
- **打开新项目（网盘风格文件夹选择器）**：Web UI 侧栏左上角 `+` 改为「打开新项目」，点击后打开文件夹选择器——顶部显示当前文件夹路径与面包屑，中间为文件夹列表 / 空状态，底部三个按钮「选择文件夹 / 新建文件夹 / 取消」；点「新建文件夹」输入名称后会在当前目录创建并自动进入新文件夹，可继续浏览 / 新建 / 取消；点「选择文件夹」即打开该项目并新建持久化对话。
- **项目 `…` 菜单**：Web UI 侧栏每个项目右侧的 `+` 改为 `…` 菜单（默认隐藏、悬停显示），包含「在 xx 项目开始新会话」「重命名」「上移」「下移」「移除」。重命名只修改 Web UI 中显示的项目名称，不改磁盘目录；上移 / 下移调整项目顺序并保存；移除会从列表中隐藏该项目并关闭对应工作区，若文件夹为空会询问是否同时删除目录（非空仅移除项目、不删除文件）。在电脑浏览器中于项目上右键可呼出同一菜单。
- **桌面端项目 `+` 悬停显示**：桌面主界面项目右侧的 `+` 按钮功能不变（新建对话），改为与 `…` 一致的显示逻辑：默认隐藏，鼠标悬停项目行时显示。

## v1.2.1

Web UI 与桌面设置改进：开关移到「设置 → 网络」，新增配色主题，修复设置页保存按钮悬浮，新对话持久化并支持选择 / 新建项目。

### 改进

- **Web UI 开关移至「设置 → 网络」**：桌面端「设置 → 网络」新增「Web UI」区块，可开关内置 Web UI 并设置端口、监听地址与访问密钥；默认关闭，需在「设置 → 网络」中开启。
- **配色主题**：Web UI 设置页新增「外观 → 配色主题」，支持深色、浅色（背景 rgb(235, 235, 236)）与跟随系统，切换立即生效并保存在当前浏览器。
- **新对话绑定项目并持久保存**：Web UI 中点击「新对话」会先选择项目（列出已有项目），也可「新建项目」输入文件夹路径（不存在时自动创建）；新对话以持久化线程创建并绑定到所选项目，切换对话或重启后仍可在对应项目下找回。
- **修复设置页保存按钮悬浮**：保存按钮改为固定在设置页内容末尾，不再悬浮遮挡内容。

## v1.2.0

内置 Web UI 升级到 1.2.0：界面尽量还原桌面端，按项目分组管理对话，输入框下方提供模型 / 思考强度 / Profile / 上下文用量控件，并新增设置页。

### 新增 / 改进

- **按项目分组的对话侧栏**：侧栏按项目（工作区路径）分组，显示项目名、每个项目下的对话标题与相对时间（刚刚 / 几分钟前 / 昨天 / 日期）；每个项目右侧的 `+` 可直接在该项目新建对话（项目尚未在桌面端打开时自动打开并加载 AI 面板），悬停对话可内联重命名或归档（删除），运行中的对话带绿色状态点；分组可折叠并记住折叠状态，当前打开的对话自动展开。
- **输入框下方控件**：还原桌面端输入区底部的控件行——Profile 选择（如「总指挥」）、模型选择（按提供方分组列出可用模型）、思考强度（关闭 / 各档强度，按当前模型支持的档位显示）、右侧上下文用量环（已用 / 上限 tokens 与百分比，70% 起变黄、90% 起变红）。切换后即时生效并同步到桌面端。
- **设置页**：侧栏或顶栏齿轮进入。可修改 Web UI 启用开关、端口、监听地址、访问密钥；Agent 默认模型、默认 Profile、自动保存修改、自动保留修改、自动生成对话标题、显示每轮统计；工具默认权限（每次确认 / 自动允许 / 自动拒绝）；浏览器 CDP 地址与 AI 解析额度开关；并以只读方式列出当前已认证的提供方与可用模型。保存后写入 `settings.json`，端口 / 监听地址 / 开关变化立即重启监听，密钥变化对之后的连接生效。
- **对话界面**：工具调用与「思考过程」可折叠，流式刷新时保持已展开 / 已折叠状态；上下文压缩以分隔条显示；权限确认卡片、停止生成、连接状态指示与断线自动重连保持可用；窄屏（手机）侧栏变为抽屉，设置页与弹出菜单自适应为底部弹层。
- **协议扩展**：WebSocket 新增 `init` / `get_meta` / `update_settings` / `set_model` / `set_thinking` / `set_profile` / `rename_thread` / `archive_thread` 指令，线程快照附带当前模型、Profile、思考设置与上下文用量；`new_thread` 支持指定项目路径。

## v1.1.13

内置 Web UI（手机 / 电脑浏览器远程控制对话）、修复 CDP 查询闪退、让 `browser` 工具默认对 AI 可见。

### 新增：内置 Web UI（WebSocket 实时传输）

- Zed 启动后自动在 `http://0.0.0.0:8642` 提供 Web UI，同一局域网内的手机或电脑用浏览器打开 `http://<这台电脑的局域网 IP>:8642` 即可远程控制对话。
- **密钥登录**：登录页只要求输入密钥（默认 `zed-webui`，可在 `settings.json` 中修改 `agent.web_ui_password`）；校验通过后所有数据通过一条 WebSocket 长连接实时传输。
- **实时对话**：查看对话列表、打开历史对话、新建对话、发送消息、流式接收回复与工具调用状态、停止生成、处理工具权限确认（允许 / 拒绝）；手机与电脑自适应布局（窄屏侧边栏变为抽屉）。
- **相关设置**：`agent.web_ui_enabled`（默认 `true`）、`agent.web_ui_port`（默认 `8642`）、`agent.web_ui_bind`（默认 `"0.0.0.0"`）、`agent.web_ui_password`（默认 `"zed-webui"`）。页面完全内嵌、不请求任何外网资源。

### 修复

- **CDP 查询 / 重新生成解析脚本闪退**：`async_tungstenite::tokio::connect_async` 需要 Tokio 运行时上下文，此前在 GPUI 后台执行器里直接调用导致 panic（Release 版直接退出）。现在 CDP WebSocket 连接改在 `gpui_tokio` 的 Tokio 运行时中建立，`browser` 工具与「通过 CDP 查询」「重新生成解析脚本」不再闪退。
- **`browser` 工具默认启用**：将 `browser` 加入内置工具清单（`tools!` 宏列表），并在默认的 `write` / `orchestrator` / `ask` 配置（profile）工具白名单中加入 `"browser": true`。此前工具虽已注册，但被 profile 白名单过滤，模型收不到该工具，也无法得知 Zed 支持通过 CDP 操作浏览器。
- **工具权限页支持浏览器工具**：设置 → AI → 工具权限 新增「浏览器」条目，可按动作摘要（如 `click e3`、`navigate https://example.com`）配置允许 / 确认 / 拒绝规则。

### 说明

- AI 通过 `browser` 工具的描述了解 CDP 能力与工作流：连接 `agent.browser_cdp_url`（默认 `http://127.0.0.1:9222`，可在 设置 → AI → CDP 服务器 修改）后，可列页面、获取页面快照、点击、输入、导航与执行脚本。使用前请先以 `--remote-debugging-port=9222` 启动 Edge / Chrome。

## v1.1.12

「额度管理」改为按提供方配置，新增 CDP 服务器设置页、AI 解析与脚本固化、浏览器页面额度自动解析。

### 新增 / 改进

- **CDP 服务器设置**：设置 → AI 新增「CDP 服务器」入口（位于 MCP 服务器下方），可编辑 `agent.browser_cdp_url`（默认 `http://127.0.0.1:9222`），并提供「测试连接」按钮（读取 `/json/version` 显示浏览器版本）。
- **额度查询只按提供方配置**：移除全局 `agent.usage_quota_url` / `agent.usage_quota_token`；在「设置 → AI → 额度管理」中为每个已配置的提供方单独设置查询地址（`agent.provider_quotas.<provider_id>`，接口 URL 或页面 URL 均可）与可选令牌。
- **CDP 自动解析前端页面**：通过 CDP 查询时，先在页面上下文直接请求配置地址（接口 URL 走这里）；若地址是页面或返回 HTML，则从页面已加载的资源请求中筛选 JSON 接口并解析；仍无结果时解析渲染后的页面文本（如「5h 窗口可用 106,505 / 120,000」「周额度 1,200,000」「下次重置 …」等结构）。
- **AI 解析与脚本固化**：「额度管理」页新增「AI 解析」开关（`agent.quota_ai_parse`，默认开启）与解析模型选择（`agent.quota_parser_model`，默认跟随默认模型）。首次通过 CDP 查询页面时，让模型生成纯函数解析脚本（输入页面文本与候选 JSON，输出额度窗口、余额与附加行），经静态安全检查与执行校验后固化保存到该提供方的 `provider_quotas.<id>.script`，后续查询直接复用脚本、不再调用模型；脚本失效时自动重新生成并覆盖，仍失败则回退内置解析。每个提供方卡片可「重新生成解析脚本」或「清除脚本」。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe`、`cli.exe`、`conpty.dll`、`x64/OpenConsole.exe`），解压即用。

## v1.1.11

「额度管理」页面（设置 → AI → 额度管理）：自动扫描当前已配置的提供方，每个提供方可单独设置查询地址与可选令牌，并点击「查询额度」或「通过 CDP 查询」查看最近结果；页面顶部展示用量统计。点击左侧导航「额度管理」直接打开该页。额度解析新增对 `{"limits": {"requests_per_day": N}, "today": {"requests": n}}` 这类网关格式的原生支持。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe`、`cli.exe`、`conpty.dll`、`x64/OpenConsole.exe`），解压即用。

## v1.1.10

新增原生 CDP 浏览器工具、本地用量统计与「额度管理」页面。

### 新增

- **原生 `browser` 工具（CDP）**：智能体内置浏览器工具，直接连接本机以 `--remote-debugging-port=9222` 启动的 Edge/Chrome（端点由 `agent.browser_cdp_url` 配置，默认 `http://127.0.0.1:9222`；Chromium 136+ 需使用独立的 `--user-data-dir`），支持 `list_pages`、`new_page`、`close_page`、`navigate`、`snapshot`、`click`、`type`、`press_key`、`evaluate`、`screenshot`、`wait`。`snapshot` 为页面可交互元素编号（`e1`、`e2`…），`click`/`type` 按编号操作，`screenshot` 直接把页面 PNG 返回给模型；无需安装额外的 MCP 服务器。
- **用量统计**：本地账本记录每次模型请求的输入/输出/缓存 tokens 与请求次数，按「今日 / 近 7 天 / 本次会话」以及按模型汇总，保存在 Zed 数据目录的 `usage_ledger.json`（保留 60 天）。
- **额度管理页面**（设置 → AI → 额度管理）：自动扫描当前已配置的提供方，每个提供方可单独设置额度查询地址与可选令牌（写入 `agent.provider_quotas.<provider_id>`，未单独设置时回退到全局 `agent.usage_quota_url` / `agent.usage_quota_token`）；每个提供方提供「查询额度」（HTTP 直连，带 `Authorization: Bearer`）与「通过 CDP 查询」（在已登录的浏览器标签页内发起请求，自动携带浏览器登录 Cookie）两个按钮，并显示最近一次查询结果；页面顶部同时展示用量统计。
- **通用额度响应解析**：支持 JSON 窗口（`limit`/`used`/`remaining`/`reset_at`）、余额字段、`x-ratelimit-*` 等限流响应头、429/503 的 `Retry-After` 与纯文本兜底；同时支持 `{"limits": {"requests_per_day": N, "tokens_per_day": M}, "today": {"requests": n, "tokens": m}}` 这类网关格式（按 `<metric>_per_<window>` 与当日已用配对），无需额外部署格式转换代理。结果缓存 60 秒，失败只在页面内提示，不影响模型调用。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe`、`cli.exe`、`conpty.dll`、`x64/OpenConsole.exe`），解压即用。

## v1.1.9

修复 Windows 版智能体终端命令输出被截断、只剩最后一行的问题。

### 修复

- **Windows 终端随包附带 ConPTY 组件**：Windows 绿色版解压后包含 `conpty.dll` 与 `x64/OpenConsole.exe`（来自 Windows Terminal 的 ConPTY 实现），终端不再回退到系统自带的简化 ConPTY（日志 `Using Windows API for pseudoconsole`）。此前交叉编译跳过了 `crates/zed/build.rs` 的 ConPTY 安装，导致终端窗口变矮时输出被整屏重绘覆盖、滚动历史丢失，智能体通过终端工具只能拿到最后一行；现在与上游 Windows 版一致使用 `Using conpty.dll for pseudoconsole`。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe`、`cli.exe`、`conpty.dll`、`x64/OpenConsole.exe`），解压即用。

## v1.1.8

修复「Open in WSL」在 GitHub API 匿名限流时报 403 失败的问题。

### 修复

- **WSL 远程连接不再依赖 GitHub API**：连接 WSL/SSH 远程时，下载 Linux 端 `zed-remote-server` 改为直接拼 `github.com` 的 Release 资产地址（`zed-remote-server-linux-x86_64.gz` / `.zip`），不再先请求 `api.github.com` 查询 Release，避免匿名访问被限流导致 `status error 403, API rate limit exceeded` 而连不上；直接地址不可用时才回退到 API 查询。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.7

修复 Windows 版通过 WSL 远程打开 WSL 内项目失败的问题。

### 修复

- **WSL 远程连接**：Windows 版点「Open in WSL」打开 WSL 文件系统里的项目时，不再报 `failed ensuring server binary: Downloading remote server binary ... auto-update not initialized`。原因是离线定制版没有初始化自动更新器，而连接 WSL/SSH 远程时下载并启动 Linux 端 `zed-remote-server` 依赖它。现在启动时重新初始化更新器（`auto_update` 设置默认仍为 `false`，不会在后台检查或安装更新），连接 WSL 时按当前版本从 GitHub Releases 下载 `zed-remote-server-linux-x86_64.gz` 并上传到 WSL 的 `~/.zed_server/` 运行。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.6

打开或选择新项目时自动进入新对话，空项目的「暂无对话」改为可点击的「新对话」按钮。

### 改进

- **打开项目自动创建新对话**：在侧边栏项目切换器选择项目、打开本地/远程文件夹或新建项目后，若该项目没有可恢复的对话或终端，智能体会话面板会自动创建一个新的对话草稿，光标直接落在输入框，不再停留在空白面板。
- **「暂无对话」改为「新对话」按钮**：侧边栏项目分组下没有对话时，原来的「暂无对话」占位文本改为「新对话」按钮，点击直接在该项目下开始新对话（项目尚未打开时会先打开再新建对话）。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.5

排队消息支持三种投递方式，默认「引导」会把消息注入正在运行的回合而不是打断它。

### 改进

- **排队消息三种投递方式**：智能体生成/思考期间输入的消息排队后，可在排队消息上选择：
  - **引导**（默认）：在当前回合的下一步把消息注入进去，智能体在同一回合里继续处理，不再中断当前回合；
  - **结束后发送**：等智能体自然完成当前回合后，再把消息作为新回合发送；
  - **立刻发送**：中断当前生成并立即发送。
- 多条输入仍会合并为一条排队消息（文本之间以空行分隔）；排队消息在真正注入后自动移出队列。
- 排队消息按钮与提示文案汉化更新（`引导` / `结束后发送` / `立刻发送`）。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.4

- 移除发布说明与 README 中的「未签名」提示。

## v1.1.3

构建与发布改为 GitHub Actions 全自动，并新增语言服务器下载开关。

### 改进

- **语言服务器与 Node 下载开关**：新增 `global_lsp_settings.allow_binary_download`（默认 `true`，保持上游行为：本地找不到语言服务器时从 GitHub Releases、npm 仓库或 nodejs.org 下载，适用于 clangd、rust-analyzer、gopls、ruff/ty/pyrefly、vtsls、pyright、JSON/YAML/CSS/Bash/ESLint/Tailwind 等）。受限内网或完全离线环境可设为 `false` 禁止所有自动下载，并用 `lsp.<server>.binary.path` 指定本地服务器。
- **默认不自动安装扩展**：`auto_install_extensions` 默认改为空（原先默认自动安装 `html` 扩展，会访问扩展市场）。
- **自动构建与发布**：`.github/workflows/release.yml` 在 push 到 `main` 后自动运行——`ubuntu-22.04` 上并行构建 Linux（原生，clang-18）与 Windows（`cargo-xwin` 交叉编译，clang-19 + 预编译 D3D11 着色器 + `livekit-rust-sdks` 的 `jsep.h` 补丁），成功后自动创建下一个补丁版本的标签与 Release，并上传 `zed-zh-linux-x86_64.tar.gz` 与 `zed-zh-windows-x86_64.zip`。
- 发布说明优先取本文件对应版本的 `## vX.Y.Z` 小节，没有对应小节时自动列出上次发布以来的提交；支持手动指定版本（`gh workflow run release.yml -f version=vX.Y.Z`）与只构建不发布（`-f dry_run=true`）。
- 移除继承自上游的三平台安装包流水线（`.deb`、Inno Setup 安装器、`.dmg`、`remote-server` 包）与 `verify_version` 上游版本校验 job。
- 构建时关闭 release 调试信息（`CARGO_PROFILE_RELEASE_DEBUG=0`）以降低磁盘与链接内存占用，产物仍经 `llvm-objcopy --strip-unneeded` 处理。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.2

启用对话中向用户提问的工具，智能体可以在任务中途提问并等待回答后继续。

### 新增

- **对话中提问（`ask_user`）**：默认 profile（Write、总指挥、Ask）启用 `ask_user` 工具。智能体需要用户做决策或补充信息时，会在对话中显示提问卡片（可选项和/或输入框），用户回答后智能体继续工作。
- 总指挥指令补充：信息不足或需要用户做关键决策时用 `ask_user` 提问并等待回答，不要只在文字里提问后结束回合。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.1

修复内网自定义 OpenAI 兼容接口下的上下文压缩失败，并改进智能体思考期间的排队消息行为。

### 修复

- **上下文压缩空总结**：自动/手动压缩第一轮没有拿到正文时不再直接失败，而是自动重试：
  - 第二次使用简短中文提示词、关闭思考（对支持该开关的模型），并给出按上下文余量计算的明确输出预算（默认 16k，最多 32k）；
  - 第三次恢复模型默认思考设置再试一次；
  - 若仍然只有思考内容没有正文，则把思考内容作为总结保底，避免整轮对话被卡住。
- 修复部分测试代码缺少新增设置字段导致 `cargo test` 无法编译的问题。

### 改进

- **排队消息默认引导**：智能体生成/思考期间发送的消息默认开启「引导」，在下一步边界中断并发送，不再等待整轮结束；仍可在排队消息上手动关闭。
- **多条输入合并**：思考期间连续输入的多条消息会合并为一条排队消息（文本之间以空行分隔），一起发送。

### 下载

- `zed-zh-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI）。
- `zed-zh-windows-x86_64.zip`：Windows 绿色版（`zed.exe` 与 `cli.exe`），解压即用。

## v1.1.0

在 v1.0.0 基础上的功能与修复版本，新增 Windows 绿色版。

### 新增

- **总指挥（orchestrator）**：内置 `总指挥` agent profile 与自定义指令（`agent.profiles.<id>.instructions`），自动判断是否派发子智能体；左侧会话列表当前对话下方显示子智能体树（可展开/折叠、点击打开、可停止）。
- **后台子智能体**：`spawn_agent` 默认 `background: true`，立即返回 `session_id`，父线程继续工作；子智能体完成时发送 `[子智能体完成通知]` 并唤醒父线程；需要同步等待时传 `background: false`。
- **独立 git worktree 隔离**：每个新子智能体在独立 git worktree（分支 `zed-subagent-<slug>-<8hex>`）中工作，完成时自动提交并尝试合并回主工作区，冲突时中止合并并在通知中给出 worktree 路径、分支与冲突文件；`agent.subagent_worktree_isolation`（默认 `true`）可关闭。
- **`agent.auto_keep_edits`**（默认 `true`）：回合结束时自动保留 AI 的文件修改，不再弹出「全部拒绝 / 全部保留」审核卡片。
- **Windows 版（绿色版）**：交叉编译（`cargo xwin`）产出 `zed.exe` 与 `cli.exe`，zip 解压即用；已在本机 Windows 11 实测启动、中文界面、D3D11 渲染与 AI 对话。
- **汉化补全**：@ 菜单、输入框占位符、工具权限页、子智能体卡片等。
- **编辑预测**：提供方列表新增「关闭」（`edit_predictions.provider = "none"`）；移除编辑预测菜单里的「Sign In」「Learn More」「View Docs」与 Zeta 推广文案。

### 构建

- 发布产物改用 `--release` + `.cargo/bundle-config.toml`（`opt-level = "z"`、thin LTO、`--icf=safe`）并 strip 调试信息，体积明显减小（Linux tar.gz 约 102 MB，Windows zip 约 138 MB）。
- Linux 版：`zed-zh-linux-x86_64.tar.gz`（含 `zed-editor` 与 `zed` CLI）。
- Windows 版：`zed-zh-windows-x86_64.zip`（绿色版，含 `zed.exe` 与 `cli.exe`）。

### 说明

- 模型 API Key 通过环境变量（如 `OPENAI_API_KEY`）或界面「配置提供方」注入，不要提交到仓库。
- 未签名构建：Windows SmartScreen 提示未知发布者时点「更多信息 → 仍要运行」。

## v1.0.0

首个版本：基于 [ReachForStar/zed-ZH_CN](https://github.com/ReachForStar/zed-ZH_CN)（Zed 1.33.0）的简体中文离线定制版。

### 本版定制

- **界面**：顶部菜单栏常驻、标题栏单行布局、侧边栏顶部「开始新对话」按钮、项目组 `+` 按钮常显、终端停靠到右侧栏下方、无打开文件时 AI 面板自动拓宽。
- **去除联网依赖**：移除登录 / 账号体系、遥测与自动更新（含「检查更新」「发行说明」菜单）、外部链接与反馈入口、ACP 注册表刷新、扩展市场（改为纯本地导入扩展）。
- **AI**：新增 `agent.auto_save_edits` 设置（AI 改完文件自动保存）、重写自动压缩提示词、支持 OpenAI 兼容接口（可自定义模型配置）。
- **主题**：新增 `Trae Dark` 暗色主题。

### 下载

- `zed-zh-v1.0.0-linux-x86_64.tar.gz`：Linux x86_64 可执行文件（`zed-editor` 与 `zed` CLI），解压后运行 `./zed-editor`。
- 源码：本仓库 `main` 分支（tag `v1.0.0`）。

### 说明

- 模型 API Key 请配置在 `~/.config/zed/settings.json` 的 `language_models.openai_compatible` 中，不要提交到仓库。
- 本版本为未签名构建，仅用于内网 / 离线环境。

### 后续提交（已包含在 v1.1.0）

- 总指挥（`orchestrator`）agent profile、自定义指令与子智能体树（左侧会话列表，可展开/折叠）。
- 后台子智能体（`spawn_agent` 默认 `background: true`，完成时通知父线程）与独立 git worktree 隔离（`agent.subagent_worktree_isolation`）。
- `agent.auto_keep_edits`：回合结束时自动保留 AI 文件修改。
- 补全 @ 菜单、输入框占位符、工具权限页、子智能体卡片等汉化。
- Windows 交叉编译支持（`cargo xwin`）。

---

# 上游汉化分支（ReachForStar/zed-ZH_CN）v1.33.0 发布说明

> 以下内容继承自汉化分支，描述其 1.33.0 版本；其中三平台安装包与自动更新相关说明不适用于 Zed-zh。

本版本发布为 **v1.33.0**，版本号与上游最新正式 release（`v1.33.0`）相同；上游 `main` 的开发号已到 `1.35.0`。代码基线为 upstream/main 的 `ea378e1a69`，相比上次发布（`v1.32.0`，基线 `1ca4abb38f`）覆盖 76 个上游提交、414 个文件变更。

### Zed 上游更新（1.32.0 之后）

- **安装与更新**：重写并精简 Windows 安装器（`zed.iss` 从 1363 行降到 485 行），`auto_update_helper` 改用 `updater.rs` / `appx.rs`，`explorer_command_injector` 换成 `explorer_command`，`AppxManifest.xml.in` 改为模板；修复 snap 的宿主库搜索。
- **智能体与 ACP**：ACP SDK 从 5.8.0 升到 5.9.0，支持 ACP v2 会话回溯（session rewind），外部智能体线程可用 `session/fork` 分叉；改进 `zed://agent` 导入提示词的防护（折叠连续空行、长提示词需滚动到底）；新增 `agents sidebar: import threads` 命令；终端工具输出上限可配置；OpenAI Responses 上报缓存写入 token。
- **GPUI 与渲染**：屏幕捕获从 GPUI 移入 Zed 的 `crates/screen_capture`；scoped background execution 改为 owned GPUI tasks；修复线性渐变 stop 顺序回归；GPUI 发布遵循设置并使用按次版本的分支；字体缺少小写 `m` 字形时正常回退。
- **编辑器与搜索**：项目搜索运行后保持输入焦点；修复折叠 excerpt 的相对行号、增量 JSON 解析崩溃、多字节字符后取消注释、软换行折叠占位符 panic、剪切整行残留末行、多光标与 multibuffer 性能、LSP 补全预选、on-type formatting 缩进、粘贴空首行缩进、hunk 控件遮挡光标行等问题。
- **终端与平台**：终端上下文菜单新增「在编辑器中打开输出 / 选区」；macOS 项目面板支持 Quick Look；Markdown 预览支持 C4 等更多 Mermaid 图表；Windows 沙箱终端优先使用 Git Bash；Linux Wayland 输入法当前段高亮与光标移动、layer-shell 尺寸、X11 拖放坐标缩放修复。
- **沙箱与安全**：SSH 上传前校验路径；沙箱保护项目 `.zed` 与 `.agents/skills` 目录；macOS seatbelt 配置调试；Linux 沙箱代理 `futimens` 与旧 `utime` 系统调用；改进 `http_proxy` 地址处理；项目级 grep 跳过符号链接；collab 禁止 guest 运行项目自定义 MCP，拒绝 guest 恢复已回收条目；RPC 移除 PKCS#1 v1.5 回退并限制消息解压上限。
- **开发容器与 REPL**：功能选项值在 `devcontainer-features.env` 中加引号；`initializeCommand` 非零退出时启动失败；修复 Windows 主机上的字符串形式 `initializeCommand`；打开 dev container 前请求 worktree 信任；REPL 读取 kernelspec 环境变量以支持本地 Python 环境。
- **依赖与工具**：Wasmtime 升到 48.0.11；GPUI 更新到 `ae352876`；启用 chrono 的 clock feature；更新 OpenAI 模型列表；C/C++ 补全名称在前、类型在后；修复 copilot 编辑后无效 anchor panic。

### 修复与保留特性 (本 fork)

- **大文件保护**：新增 `max_file_size` 硬上限（默认 512 MiB，`0` 不限制），超过上限的文件直接拒绝打开并提示调整设置；大文件超过阈值时按纯文本打开，避免语法树与 LSP 全文副本耗尽内存。
- **DEB 运行时依赖**：`script/bundle-linux-deb` 继续用 `dpkg-shlibdeps` 按 ELF 符号生成 `Depends`，并用临时 `dpkg-gensymbols` 排除包内自提供的库；Ubuntu 22.04 / 24.04 / 26.04 容器安装验证通过。
- **不再打包 `libstdc++.so.6`**：避免包内旧副本经 `DT_RPATH` 抢占宿主 GPU 驱动依赖。
- **智能体 `/reload` 内置命令**：重扫技能目录、重建项目上下文、按设置重连 MCP 服务器并重新发布可用命令，不触发模型调用。
- **审查修正**：Vim 字符可视模式 yank 高亮测试补断言；dev_container 环境变量测试改用 `vars_os()` 过滤后比较；dev container 目录上传按文件类型分流；remote_server TCP 启动输入加 10 MiB 上限。
- **保留的 fork 特性**：上下文压缩后的条目回收（`drop_compacted_entries`）、外部智能体自动压缩与三档日志、`fs_watcher` 健康检查（`check_watch_health` + `WatchBackend::watched_paths`）、表格与 SQLite/CSV 预览的内联设置面板、Markdown 标题内 KaTeX 字号与 `pending_heading_scroll` 滚动、`third_party/notify` path vendor、`README.md` 顶部两行提示。

### 汉化 (本 fork)

- en / zh-CN 各 4054 键，代码静态引用 3966 键，`scripts/i18n/check-missing-keys.py` 0 问题；覆盖 70 个模块。
- 本轮合并新增 10 个键、更新 3 个键、清理 31 个死键；上游新增界面文案均已补 en 与 zh-CN 两侧。

### 安装包与发布链路

- **Ubuntu / Debian**：`zed-zh-cn_1.33.0_amd64.deb`，安装到 `/usr/lib/zed`，注册 `/usr/bin/zed`、桌面项与图标；`Depends` 由 `dpkg-shlibdeps` 生成并带最低版本约束，同一份包可装 22.04 / 24.04 / 26.04。另附 `zed-linux-x86_64.tar.gz`。
- **Windows**：`Zed-x86_64.exe`（Inno Setup 安装器）；**macOS**：`Zed-aarch64.dmg`（`macos-26` runner，显式校验 SDK ≥ 26）。三平台另附 `zed-remote-server-*`。
- **版本号**：`1.33.0` 与上游最新正式 release 相同；`release.yml` 校验版本不低于上游正式版、与 `Cargo.lock` 一致，且标签名与 `crates/zed/Cargo.toml` 一致。
- `run_tests.yml` 仅手动触发，`check_style` 含汉化键完整性检查。

### 验证

- 上游合并阶段的 `cargo check --workspace --all-targets`、`clippy --all-targets -- -D warnings`、`cargo fmt --all --check` 通过；受影响 crate 的 3453 项测试通过、3 项忽略。
- DEB 依赖测试 6 项断言通过；重打载荷在 Ubuntu 22.04 / 24.04 / 26.04 容器内安装并执行 `zed --version` 均成功。
- `scripts/i18n/check-missing-keys.py` 0 问题；`scripts/sync-upstream-version.py --check-not-behind stable` 通过；标签与 `crates/zed/Cargo.toml` 版本一致。

### 已知说明

- 本构建未经代码签名：Windows 可能触发 SmartScreen；macOS 可能被 Gatekeeper 拦截（右键「打开」或执行 `xattr -dr com.apple.quarantine /Applications/Zed.app`）。
- deb 安装后应用内自动更新只支持 `zed.app` 布局的原地替换，会反复下载同一版本；升级请重新安装对应版本的 `.deb`。
- 应用内「查看更新说明」优先取上游正文，为空时回退到本仓库 Release 正文（即本文件）。
- 详细变更列表见下方自动生成的变更记录。
