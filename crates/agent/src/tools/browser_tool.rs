use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol::v2::schema as acp;
use anyhow::{Context as _, Result, anyhow, bail};
use async_tungstenite::tokio::{ConnectStream, connect_async};
use async_tungstenite::tungstenite::Message as WsMessage;
use futures::{AsyncReadExt as _, FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, BackgroundExecutor, Task};
use http_client::{AsyncBody, HttpClient, HttpClientWithUrl};
use language_model::{LanguageModelImage, LanguageModelToolResultContent};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use ui::SharedString;

use crate::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};

const CDP_TIMEOUT: Duration = Duration::from_secs(20);

/// Drives a running Edge/Chrome instance through the Chrome DevTools Protocol (CDP).
///
/// The browser must be started with a remote debugging port, e.g.
/// `msedge.exe --remote-debugging-port=9222 --user-data-dir=<dedicated profile dir>`
/// (Chromium 136+ ignores remote debugging on the default profile directory).
/// The endpoint is configurable through the `agent.browser_cdp_url` setting.
///
/// Workflow: call `list_pages` (or `new_page`), then `snapshot` to get a compact text view of
/// the page where interactive elements carry refs like `[e3]`. Pass that ref to `click` or
/// `type`. After navigation or DOM changes, call `snapshot` again because refs are reassigned
/// each time. Use `screenshot` to see the page visually, and `evaluate` to run JavaScript.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BrowserToolInput {
    /// The action to perform.
    pub action: BrowserAction,
    /// Target page id from `list_pages`. Defaults to the first open page.
    #[serde(default)]
    pub page_id: Option<String>,
    /// URL to open for `navigate` or `new_page`.
    #[serde(default)]
    pub url: Option<String>,
    /// Element reference from `snapshot` (for example `e3`) for `click` and `type`.
    #[serde(default, rename = "ref")]
    pub element_ref: Option<String>,
    /// Text to enter for `type`.
    #[serde(default)]
    pub text: Option<String>,
    /// JavaScript expression for `evaluate`. The value of the expression is returned.
    #[serde(default)]
    pub expression: Option<String>,
    /// Key name for `press_key`: `Enter`, `Tab`, `Escape`, `Backspace`, `Delete`, `Space`,
    /// `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End`, `PageUp`, `PageDown`,
    /// or a single character.
    #[serde(default)]
    pub key: Option<String>,
    /// Milliseconds to wait for `wait` (default 1000, max 30000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BrowserAction {
    /// List open browser pages with their ids, titles and URLs.
    ListPages,
    /// Open a new tab (optionally at `url`).
    NewPage,
    /// Close the page identified by `page_id`.
    ClosePage,
    /// Navigate the page to `url` and wait for it to load.
    Navigate,
    /// Return a compact text view of the page: interactive elements with refs (`[e1] ...`) plus visible text.
    Snapshot,
    /// Click the element referenced by `ref`.
    Click,
    /// Focus the element referenced by `ref` and type `text` into it.
    Type,
    /// Send a key press to the page.
    PressKey,
    /// Evaluate `expression` in the page and return its value.
    Evaluate,
    /// Capture a PNG screenshot of the page.
    Screenshot,
    /// Wait for `timeout_ms` milliseconds.
    Wait,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BrowserToolOutput {
    Text(String),
    Image(LanguageModelImage),
}

impl BrowserToolOutput {
    fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }
}

impl From<BrowserToolOutput> for LanguageModelToolResultContent {
    fn from(output: BrowserToolOutput) -> Self {
        match output {
            BrowserToolOutput::Text(text) => LanguageModelToolResultContent::Text(text.into()),
            BrowserToolOutput::Image(image) => LanguageModelToolResultContent::Image(image),
        }
    }
}

pub struct BrowserTool {
    http_client: Arc<HttpClientWithUrl>,
    executor: BackgroundExecutor,
}

impl BrowserTool {
    pub fn new(http_client: Arc<HttpClientWithUrl>, executor: BackgroundExecutor) -> Self {
        Self {
            http_client,
            executor,
        }
    }
}

impl AgentTool for BrowserTool {
    type Input = BrowserToolInput;
    type Output = BrowserToolOutput;

    const NAME: &'static str = "browser";

    fn kind() -> acp::ToolKind {
        acp::ToolKind::Other
    }

    fn initial_title(
        &self,
        input: Result<Self::Input, serde_json::Value>,
        _cx: &mut App,
    ) -> SharedString {
        match input {
            Ok(input) => match input.action {
                BrowserAction::Navigate | BrowserAction::NewPage => {
                    let url = input.url.unwrap_or_default();
                    format!("Browser: open {}", url.trim()).into()
                }
                BrowserAction::Snapshot => "Browser: snapshot page".into(),
                BrowserAction::Screenshot => "Browser: screenshot".into(),
                BrowserAction::Click => "Browser: click".into(),
                BrowserAction::Type => "Browser: type".into(),
                BrowserAction::Evaluate => "Browser: evaluate script".into(),
                BrowserAction::ListPages => "Browser: list pages".into(),
                BrowserAction::ClosePage => "Browser: close page".into(),
                BrowserAction::PressKey => "Browser: press key".into(),
                BrowserAction::Wait => "Browser: wait".into(),
            },
            Err(_) => "Browser".into(),
        }
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<Self::Output, Self::Output>> {
        let http_client = self.http_client.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |cx| {
            let input = input
                .recv()
                .await
                .map_err(|e| BrowserToolOutput::text(e.to_string()))?;

            let cdp_url = cx.update(|cx| {
                agent_settings::AgentSettings::get_global(cx)
                    .browser_cdp_url
                    .clone()
            });

            let summary = describe_action(&input);
            let authorize = cx.update(|cx| {
                let context = ToolPermissionContext::new(Self::NAME, vec![summary.clone()]);
                event_stream.authorize(format!("Browser: {summary}"), context, cx)
            });
            futures::select! {
                result = authorize.fuse() => result.map_err(|e| BrowserToolOutput::text(e.to_string()))?,
                _ = event_stream.cancelled_by_user().fuse() => {
                    return Err(BrowserToolOutput::text("Browser action cancelled by user"));
                }
            }

            let tokio = cx.update(|cx| gpui_tokio::Tokio::handle(cx));
            let action = cx
                .background_spawn({
                    let http_client = http_client.clone();
                    let executor = executor.clone();
                    let tokio = tokio.clone();
                    async move {
                        run_browser_action(http_client, executor, &tokio, &cdp_url, input).await
                    }
                })
                .await;

            match action {
                Ok(output) => Ok(output),
                Err(error) => Err(BrowserToolOutput::text(format!("{error:#}"))),
            }
        })
    }
}

fn describe_action(input: &BrowserToolInput) -> String {
    match input.action {
        BrowserAction::ListPages => "list pages".to_string(),
        BrowserAction::NewPage => format!("new page {}", input.url.as_deref().unwrap_or("")),
        BrowserAction::ClosePage => {
            format!("close page {}", input.page_id.as_deref().unwrap_or(""))
        }
        BrowserAction::Navigate => format!("navigate {}", input.url.as_deref().unwrap_or("")),
        BrowserAction::Snapshot => "snapshot".to_string(),
        BrowserAction::Click => format!("click {}", input.element_ref.as_deref().unwrap_or("")),
        BrowserAction::Type => format!("type into {}", input.element_ref.as_deref().unwrap_or("")),
        BrowserAction::PressKey => format!("press {}", input.key.as_deref().unwrap_or("")),
        BrowserAction::Evaluate => "evaluate script".to_string(),
        BrowserAction::Screenshot => "screenshot".to_string(),
        BrowserAction::Wait => format!("wait {}ms", input.timeout_ms.unwrap_or(1000)),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CdpTarget {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) target_type: String,
    pub(crate) title: String,
    pub(crate) url: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    pub(crate) ws_url: Option<String>,
}

pub(crate) struct CdpSession {
    stream: async_tungstenite::WebSocketStream<ConnectStream>,
    executor: BackgroundExecutor,
    next_id: u64,
}

impl CdpSession {
    pub(crate) async fn connect(
        ws_url: &str,
        executor: BackgroundExecutor,
        tokio: &tokio::runtime::Handle,
    ) -> Result<Self> {
        // `async_tungstenite::tokio::connect_async` requires a Tokio reactor context,
        // but GPUI background tasks run on the gpui scheduler. Run the connect on
        // gpui_tokio's runtime; the resulting stream is then driven from GPUI tasks.
        let url = ws_url.to_string();
        let (stream, _) = tokio
            .spawn(async move { connect_async(url).await })
            .await
            .map_err(|error| anyhow!("CDP connect task failed: {error}"))?
            .with_context(|| format!("failed to open a CDP websocket at {ws_url}"))?;
        Ok(Self {
            stream,
            executor,
            next_id: 0,
        })
    }

    pub(crate) async fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.next_id += 1;
        let id = self.next_id;
        let request = serde_json::json!({ "id": id, "method": method, "params": params });
        self.stream
            .send(WsMessage::Text(request.to_string().into()))
            .await
            .context("failed to send a CDP request")?;

        loop {
            let Self {
                stream, executor, ..
            } = self;
            let message = futures::select! {
                message = stream.next().fuse() => message
                    .context("CDP connection closed before the response arrived")?
                    .context("CDP websocket error")?,
                _ = executor.timer(CDP_TIMEOUT).fuse() => {
                    bail!("CDP {method} timed out after {}s", CDP_TIMEOUT.as_secs());
                }
            };
            let text = match message {
                WsMessage::Text(text) => text.to_string(),
                WsMessage::Binary(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_) => continue,
                WsMessage::Close(_) => bail!("CDP connection closed"),
            };
            let value: serde_json::Value =
                serde_json::from_str(&text).context("failed to parse a CDP response")?;
            if value.get("id").and_then(|id| id.as_u64()) != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                bail!("CDP {method} failed: {error}");
            }
            return Ok(value
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null));
        }
    }

    pub(crate) async fn evaluate_value(&mut self, expression: &str) -> Result<serde_json::Value> {
        let result = self
            .call(
                "Runtime.evaluate",
                serde_json::json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true,
                }),
            )
            .await?;
        if let Some(exception) = result.get("exceptionDetails") {
            let description = exception
                .get("exception")
                .and_then(|exception| exception.get("description"))
                .and_then(|description| description.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| exception.to_string());
            bail!("JavaScript error: {description}");
        }
        Ok(result
            .get("result")
            .and_then(|result| result.get("value"))
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    }

    async fn evaluate_json(&mut self, expression: &str) -> Result<serde_json::Value> {
        let value = self.evaluate_value(expression).await?;
        match value {
            serde_json::Value::String(text) => serde_json::from_str(&text)
                .with_context(|| format!("unexpected script result: {text}")),
            other => Ok(other),
        }
    }
}

async fn cdp_http_get<H: HttpClient + ?Sized>(http_client: &H, url: &str) -> Result<String> {
    let mut response = http_client
        .get(url, AsyncBody::default(), true)
        .await
        .map_err(|error| {
            anyhow!(
                "could not reach a browser CDP endpoint at {url}: {error:#}. Start Edge/Chrome with \
                 `--remote-debugging-port=9222 --user-data-dir=<a dedicated profile directory>` \
                 (Chromium 136+ ignores remote debugging on the default profile) or set \
                 `agent.browser_cdp_url` in settings."
            )
        })?;
    let status = response.status();
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .context("failed to read the CDP response body")?;
    if !status.is_success() {
        bail!(
            "CDP endpoint {url} returned status {}: {}",
            status.as_u16(),
            String::from_utf8_lossy(&body)
        );
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

pub(crate) async fn list_targets<H: HttpClient + ?Sized>(
    http_client: &H,
    cdp_url: &str,
) -> Result<Vec<CdpTarget>> {
    let body = cdp_http_get(http_client, &format!("{cdp_url}/json/list")).await?;
    let targets: Vec<CdpTarget> =
        serde_json::from_str(&body).context("failed to parse the CDP target list")?;
    Ok(targets
        .into_iter()
        .filter(|target| target.target_type == "page")
        .collect())
}

fn select_page<'a>(targets: &'a [CdpTarget], page_id: Option<&str>) -> Result<&'a CdpTarget> {
    match page_id {
        Some(page_id) => targets
            .iter()
            .find(|target| target.id == page_id || target.id.starts_with(page_id))
            .with_context(|| {
                format!("no open browser page matches id {page_id:?}; call list_pages first")
            }),
        None => targets
            .first()
            .context("the browser has no open pages; use new_page first"),
    }
}

pub(crate) async fn browser_websocket_url<H: HttpClient + ?Sized>(
    http_client: &H,
    cdp_url: &str,
) -> Result<String> {
    let body = cdp_http_get(http_client, &format!("{cdp_url}/json/version")).await?;
    let version: serde_json::Value =
        serde_json::from_str(&body).context("failed to parse the CDP version response")?;
    version
        .get("webSocketDebuggerUrl")
        .and_then(|url| url.as_str())
        .map(str::to_string)
        .context("the CDP version response has no browser websocket url")
}

fn validate_ref(element_ref: &str) -> Result<String> {
    let trimmed = element_ref.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!("invalid element ref {element_ref:?}; pass a ref from snapshot such as \"e3\"");
    }
    Ok(trimmed.to_string())
}

async fn run_browser_action(
    http_client: Arc<HttpClientWithUrl>,
    executor: BackgroundExecutor,
    tokio: &tokio::runtime::Handle,
    cdp_url: &str,
    input: BrowserToolInput,
) -> Result<BrowserToolOutput> {
    let cdp_url = cdp_url.trim_end_matches('/').to_string();

    match input.action {
        BrowserAction::ListPages => {
            let targets = list_targets(http_client.as_ref(), &cdp_url).await?;
            if targets.is_empty() {
                return Ok(BrowserToolOutput::text(
                    "No open pages. Use new_page to open one.",
                ));
            }
            let mut output = String::new();
            for (index, target) in targets.iter().enumerate() {
                if index > 0 {
                    output.push('\n');
                }
                output.push_str(&format!(
                    "{}{}: {} | {}",
                    if index == 0 { "[selected] " } else { "" },
                    target.id,
                    target.title.trim(),
                    target.url
                ));
            }
            Ok(BrowserToolOutput::text(output))
        }
        BrowserAction::NewPage => {
            let url = input
                .url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .unwrap_or("about:blank")
                .to_string();
            let ws_url = browser_websocket_url(http_client.as_ref(), &cdp_url).await?;
            let mut browser = CdpSession::connect(&ws_url, executor.clone(), tokio).await?;
            let result = browser
                .call("Target.createTarget", serde_json::json!({ "url": url }))
                .await?;
            let target_id = result
                .get("targetId")
                .and_then(|id| id.as_str())
                .context("CDP Target.createTarget returned no targetId")?
                .to_string();
            if let Ok(mut new_session) =
                browser_for_target(http_client.as_ref(), &cdp_url, &target_id, &executor, tokio).await
            {
                wait_for_ready(&mut new_session, Duration::from_secs(10), &executor)
                    .await
                    .ok();
            }
            let targets = list_targets(http_client.as_ref(), &cdp_url).await?;
            let page = targets
                .iter()
                .find(|target| target.id == target_id)
                .with_context(|| format!("newly created page {target_id} disappeared"))?;
            Ok(BrowserToolOutput::text(format!(
                "Opened new page {}: {} | {}",
                page.id, page.title, page.url
            )))
        }
        BrowserAction::ClosePage => {
            let page_id = input
                .page_id
                .clone()
                .context("close_page requires page_id (from list_pages)")?;
            let targets = list_targets(http_client.as_ref(), &cdp_url).await?;
            let target = select_page(&targets, Some(&page_id))?;
            let target_id = target.id.clone();
            let ws_url = browser_websocket_url(http_client.as_ref(), &cdp_url).await?;
            let mut browser = CdpSession::connect(&ws_url, executor.clone(), tokio).await?;
            browser
                .call(
                    "Target.closeTarget",
                    serde_json::json!({ "targetId": target_id }),
                )
                .await?;
            Ok(BrowserToolOutput::text(format!("Closed page {target_id}")))
        }
        action => {
            let targets = list_targets(http_client.as_ref(), &cdp_url).await?;
            let target = select_page(&targets, input.page_id.as_deref())?;
            let ws_url = target
                .ws_url
                .clone()
                .context("the browser page has no debugging websocket url")?;
            let mut session = CdpSession::connect(&ws_url, executor.clone(), tokio).await?;
            match action {
                BrowserAction::Navigate => {
                    let url = input
                        .url
                        .as_deref()
                        .map(str::trim)
                        .filter(|url| !url.is_empty())
                        .context("navigate requires url")?;
                    session
                        .call("Page.navigate", serde_json::json!({ "url": url }))
                        .await?;
                    wait_for_ready(&mut session, Duration::from_secs(15), &executor).await?;
                    let info = session
                        .evaluate_json(
                            "JSON.stringify({ title: document.title, url: location.href })",
                        )
                        .await
                        .unwrap_or(serde_json::Value::Null);
                    let title = info.get("title").and_then(|v| v.as_str()).unwrap_or("");
                    let final_url = info.get("url").and_then(|v| v.as_str()).unwrap_or(url);
                    Ok(BrowserToolOutput::text(format!(
                        "Navigated to {final_url} ({title})"
                    )))
                }
                BrowserAction::Snapshot => {
                    let value = session.evaluate_json(SNAPSHOT_SCRIPT).await?;
                    let title = value.get("title").and_then(|v| v.as_str()).unwrap_or("");
                    let url = value.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let interactive = value
                        .get("interactive")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let mut output = format!("URL: {url}\nTitle: {title}\n");
                    if interactive.is_empty() {
                        output.push_str("Interactive elements: none found\n");
                    } else {
                        output
                            .push_str("Interactive elements (pass the [eN] ref to click/type):\n");
                        for item in interactive {
                            if let Some(line) = item.as_str() {
                                output.push_str(line);
                                output.push('\n');
                            }
                        }
                    }
                    output.push_str("Page text:\n");
                    output.push_str(text);
                    Ok(BrowserToolOutput::text(output))
                }
                BrowserAction::Click => {
                    let element_ref = validate_ref(
                        input
                            .element_ref
                            .as_deref()
                            .context("click requires ref (from snapshot)")?,
                    )?;
                    let script = format!(
                        "(() => {{ const el = document.querySelector('[data-zed-ref=\"{element_ref}\"]'); if (!el) return JSON.stringify({{ error: 'Element [{element_ref}] was not found. Call snapshot again to refresh element refs.' }}); el.scrollIntoView({{ block: 'center', inline: 'center' }}); const r = el.getBoundingClientRect(); return JSON.stringify({{ x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height }}); }})()"
                    );
                    let value = session.evaluate_json(&script).await?;
                    if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
                        bail!("{error}");
                    }
                    let x = value.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let y = value.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    session
                        .call(
                            "Input.dispatchMouseEvent",
                            serde_json::json!({ "type": "mouseMoved", "x": x, "y": y }),
                        )
                        .await?;
                    session
                        .call(
                            "Input.dispatchMouseEvent",
                            serde_json::json!({
                                "type": "mousePressed", "x": x, "y": y,
                                "button": "left", "buttons": 1, "clickCount": 1
                            }),
                        )
                        .await?;
                    session
                        .call(
                            "Input.dispatchMouseEvent",
                            serde_json::json!({
                                "type": "mouseReleased", "x": x, "y": y,
                                "button": "left", "buttons": 0, "clickCount": 1
                            }),
                        )
                        .await?;
                    executor.timer(Duration::from_millis(200)).await;
                    Ok(BrowserToolOutput::text(format!(
                        "Clicked [{element_ref}] at ({x:.0}, {y:.0}). Call snapshot to see the updated page."
                    )))
                }
                BrowserAction::Type => {
                    let element_ref = validate_ref(
                        input
                            .element_ref
                            .as_deref()
                            .context("type requires ref (from snapshot)")?,
                    )?;
                    let text = input.text.context("type requires text")?;
                    let text_json = serde_json::to_string(&text)?;
                    let script = format!(
                        "(() => {{ const el = document.querySelector('[data-zed-ref=\"{element_ref}\"]'); if (!el) return JSON.stringify({{ error: 'Element [{element_ref}] was not found. Call snapshot again to refresh element refs.' }}); el.scrollIntoView({{ block: 'center', inline: 'center' }}); el.focus(); if (el.tagName === 'SELECT') {{ el.value = {text_json}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return JSON.stringify({{ selected: true }}); }} if (typeof el.select === 'function') {{ try {{ el.select(); }} catch (e) {{}} }} return JSON.stringify({{ focused: true }}); }})()"
                    );
                    let value = session.evaluate_json(&script).await?;
                    if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
                        bail!("{error}");
                    }
                    if value.get("selected").and_then(|v| v.as_bool()) == Some(true) {
                        Ok(BrowserToolOutput::text(format!(
                            "Selected option {text:?} in [{element_ref}]."
                        )))
                    } else {
                        session
                            .call("Input.insertText", serde_json::json!({ "text": text }))
                            .await?;
                        Ok(BrowserToolOutput::text(format!(
                            "Typed {text:?} into [{element_ref}]. Call snapshot to verify the result."
                        )))
                    }
                }
                BrowserAction::PressKey => {
                    let key = input.key.context("press_key requires key")?;
                    let definition = key_definition(&key)?;
                    let mut down = serde_json::json!({
                        "type": "keyDown",
                        "key": definition.key,
                        "code": definition.code,
                        "windowsVirtualKeyCode": definition.virtual_key_code,
                        "nativeVirtualKeyCode": definition.virtual_key_code,
                    });
                    if let Some(text) = &definition.text {
                        down["text"] = serde_json::json!(text);
                        down["unmodifiedText"] = serde_json::json!(text);
                    }
                    session.call("Input.dispatchKeyEvent", down).await?;
                    let up = serde_json::json!({
                        "type": "keyUp",
                        "key": definition.key,
                        "code": definition.code,
                        "windowsVirtualKeyCode": definition.virtual_key_code,
                        "nativeVirtualKeyCode": definition.virtual_key_code,
                    });
                    session.call("Input.dispatchKeyEvent", up).await?;
                    executor.timer(Duration::from_millis(100)).await;
                    Ok(BrowserToolOutput::text(format!("Pressed {key}")))
                }
                BrowserAction::Evaluate => {
                    let expression = input
                        .expression
                        .as_deref()
                        .context("evaluate requires expression")?;
                    let value = session.evaluate_value(expression).await?;
                    let text = match value {
                        serde_json::Value::String(text) => text,
                        other => serde_json::to_string_pretty(&other)?,
                    };
                    Ok(BrowserToolOutput::text(text))
                }
                BrowserAction::Screenshot => {
                    let result = session
                        .call(
                            "Page.captureScreenshot",
                            serde_json::json!({ "format": "png", "captureBeyondViewport": false }),
                        )
                        .await?;
                    let data = result
                        .get("data")
                        .and_then(|data| data.as_str())
                        .context("CDP Page.captureScreenshot returned no data")?;
                    Ok(BrowserToolOutput::Image(LanguageModelImage {
                        source: data.to_string().into(),
                    }))
                }
                BrowserAction::Wait => {
                    let millis = input.timeout_ms.unwrap_or(1000).min(30_000);
                    executor.timer(Duration::from_millis(millis)).await;
                    Ok(BrowserToolOutput::text(format!("Waited {millis}ms")))
                }
                BrowserAction::ListPages | BrowserAction::NewPage | BrowserAction::ClosePage => {
                    unreachable!()
                }
            }
        }
    }
}

pub(crate) async fn browser_for_target<H: HttpClient + ?Sized>(
    http_client: &H,
    cdp_url: &str,
    target_id: &str,
    executor: &BackgroundExecutor,
    tokio: &tokio::runtime::Handle,
) -> Result<CdpSession> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let targets = list_targets(http_client, cdp_url).await?;
        if let Some(target) = targets.iter().find(|target| target.id == target_id)
            && let Some(ws_url) = &target.ws_url
        {
            return CdpSession::connect(ws_url, executor.clone(), tokio).await;
        }
        if Instant::now() >= deadline {
            bail!("newly created page {target_id} did not expose a debugging websocket");
        }
        executor.timer(Duration::from_millis(200)).await;
    }
}

pub(crate) async fn wait_for_ready(
    session: &mut CdpSession,
    timeout: Duration,
    executor: &BackgroundExecutor,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let ready = session
            .evaluate_value("document.readyState")
            .await
            .ok()
            .and_then(|value| value.as_str().map(str::to_string));
        match ready.as_deref() {
            Some("complete") | Some("interactive") => return Ok(()),
            _ if Instant::now() >= deadline => return Ok(()),
            _ => executor.timer(Duration::from_millis(150)).await,
        }
    }
}

struct KeyDefinition {
    key: String,
    code: String,
    virtual_key_code: i64,
    text: Option<String>,
}

fn key_definition(key: &str) -> Result<KeyDefinition> {
    let (name, code, virtual_key_code, text) = match key {
        "Enter" => ("Enter", "Enter", 13, Some("\r")),
        "Tab" => ("Tab", "Tab", 9, None),
        "Escape" | "Esc" => ("Escape", "Escape", 27, None),
        "Backspace" => ("Backspace", "Backspace", 8, None),
        "Delete" => ("Delete", "Delete", 46, None),
        "Space" => (" ", "Space", 32, Some(" ")),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38, None),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40, None),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39, None),
        "Home" => ("Home", "Home", 36, None),
        "End" => ("End", "End", 35, None),
        "PageUp" => ("PageUp", "PageUp", 33, None),
        "PageDown" => ("PageDown", "PageDown", 34, None),
        other if other.chars().count() == 1 => {
            let ch = other.chars().next().unwrap();
            (other, other, ch.to_ascii_uppercase() as i64, Some(other))
        }
        other => bail!(
            "unsupported key {other:?}; use Enter, Tab, Escape, Backspace, Delete, Space, \
             ArrowUp/Down/Left/Right, Home, End, PageUp, PageDown or a single character"
        ),
    };
    Ok(KeyDefinition {
        key: name.to_string(),
        code: code.to_string(),
        virtual_key_code,
        text: text.map(str::to_string),
    })
}

const SNAPSHOT_SCRIPT: &str = r#"
(() => {
  const MAX_TEXT = 8000;
  const MAX_ELEMENTS = 200;
  const selector = 'a[href],button,input,select,textarea,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="combobox"],[role="tab"],[contenteditable="true"],[onclick]';
  const isVisible = (el) => {
    const style = window.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  };
  document.querySelectorAll('[data-zed-ref]').forEach((el) => el.removeAttribute('data-zed-ref'));
  const interactive = [];
  let count = 0;
  for (const el of document.querySelectorAll(selector)) {
    if (count >= MAX_ELEMENTS) break;
    if (!isVisible(el)) continue;
    count += 1;
    const ref = 'e' + count;
    el.setAttribute('data-zed-ref', ref);
    const tag = el.tagName.toLowerCase();
    let label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || '').trim().replace(/\s+/g, ' ').slice(0, 80);
    const parts = ['[' + ref + ']', tag];
    const role = el.getAttribute('role');
    if (role) parts.push('role=' + role);
    if (el.type && tag === 'input') parts.push('type=' + el.type);
    if (label) parts.push(JSON.stringify(label));
    if (tag === 'a' && el.getAttribute('href')) parts.push('-> ' + el.getAttribute('href').slice(0, 200));
    if (el.disabled) parts.push('(disabled)');
    if (el.checked === true) parts.push('(checked)');
    if ((tag === 'input' || tag === 'textarea') && el.value) parts.push('value=' + JSON.stringify(String(el.value).slice(0, 80)));
    interactive.push(parts.join(' '));
  }
  let text = (document.body ? document.body.innerText : '').trim().replace(/\n{3,}/g, '\n\n');
  if (text.length > MAX_TEXT) text = text.slice(0, MAX_TEXT) + '\n...(truncated)';
  return JSON.stringify({ title: document.title, url: location.href, interactive: interactive, text: text });
})()
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_element_refs() {
        assert_eq!(validate_ref("e3").unwrap(), "e3");
        assert_eq!(validate_ref(" e12 ").unwrap(), "e12");
        assert!(validate_ref("").is_err());
        assert!(validate_ref("e3'); alert(1); //").is_err());
    }

    #[test]
    fn selects_pages_by_id_or_first() {
        let targets = vec![
            CdpTarget {
                id: "AAA111".into(),
                target_type: "page".into(),
                title: "First".into(),
                url: "https://example.com".into(),
                ws_url: Some("ws://127.0.0.1:9222/devtools/page/AAA111".into()),
            },
            CdpTarget {
                id: "BBB222".into(),
                target_type: "page".into(),
                title: "Second".into(),
                url: "https://example.org".into(),
                ws_url: Some("ws://127.0.0.1:9222/devtools/page/BBB222".into()),
            },
        ];
        assert_eq!(select_page(&targets, None).unwrap().id, "AAA111");
        assert_eq!(select_page(&targets, Some("BBB222")).unwrap().id, "BBB222");
        assert_eq!(select_page(&targets, Some("BBB")).unwrap().id, "BBB222");
        assert!(select_page(&targets, Some("CCC")).is_err());
        assert!(select_page(&[], None).is_err());
    }

    #[test]
    fn maps_common_keys() {
        let enter = key_definition("Enter").unwrap();
        assert_eq!(enter.code, "Enter");
        assert_eq!(enter.virtual_key_code, 13);
        assert_eq!(enter.text.as_deref(), Some("\r"));
        assert!(key_definition("NotAKey").is_err());
        let char_key = key_definition("a").unwrap();
        assert_eq!(char_key.key, "a");
    }
}
