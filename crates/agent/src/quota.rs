//! Generic usage/quota querying for configured provider endpoints.
//!
//! Each provider can configure its own `url` (an API endpoint or a web page) and
//! optional `token` in Settings > AI > 额度管理 (`agent.provider_quotas`). Two
//! query paths are supported:
//!
//! - **HTTP**: a direct `GET` from Zed, with `Authorization: Bearer <token>`
//!   when a token is configured.
//! - **CDP**: executed inside a tab of the already-running browser (see
//!   `agent.browser_cdp_url`), so endpoints and pages that authenticate via the
//!   browser's logged-in session work without copying any token.
//!
//! CDP queries first try a direct `fetch` of the configured URL in the page
//! context (for API endpoints). When the URL is a page (or returns HTML), the
//! page is inspected: candidate JSON responses loaded by the page are fetched
//! and parsed, and the rendered page text is parsed as a fallback. When AI
//! parsing is enabled, a language model turns the page sample into a pure
//! parsing script, which is validated, executed and returned so the UI can
//! persist it as a reusable script for later queries.
//!
//! Responses are parsed generically: JSON objects/arrays with
//! `limit`/`used`/`remaining`/`reset_at` windows, `limits` + `today` gateway
//! shapes, balance-style fields, rate-limit headers, `Retry-After` on 429/503,
//! DOM text patterns, and finally a raw-text fallback. Results are cached for
//! [`CACHE_TTL`] seconds.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};
use chrono::DateTime;
use futures::{AsyncReadExt as _, StreamExt as _};
use gpui::{AsyncApp, BackgroundExecutor};
use http_client::{AsyncBody, HttpClient, Request};
use language_model::{
    LanguageModel, LanguageModelCompletionEvent, LanguageModelRegistry, LanguageModelRequest,
    LanguageModelRequestMessage, Role,
};
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zed_i18n::t;

use crate::tools::browser_tool::{
    CdpSession, browser_for_target, browser_websocket_url, list_targets, wait_for_ready,
};

const CACHE_TTL: Duration = Duration::from_secs(60);
const RAW_LIMIT: usize = 4000;
const MAX_LINES: usize = 24;
const SAMPLE_TEXT_LIMIT: usize = 20_000;
const SAMPLE_JSON_BODY_LIMIT: usize = 100_000;
const SAMPLE_JSON_COUNT_LIMIT: usize = 8;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaReport {
    pub ok: bool,
    /// Where the result came from: `"http"`, `"cdp"` (direct API fetch),
    /// `"cdp-json"` (JSON response discovered on the page), `"cdp-page"`
    /// (rendered page text), `"cdp-ai"` (freshly generated AI script) or
    /// `"cdp-script"` (solidified AI script).
    pub source: String,
    pub lines: Vec<String>,
    /// Raw response body (truncated) for the details view.
    pub raw: String,
    pub error: Option<String>,
    pub fetched_at_ms: i64,
}

impl QuotaReport {
    pub fn error(source: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            source: source.to_string(),
            lines: Vec::new(),
            raw: String::new(),
            error: Some(message.into()),
            fetched_at_ms: now_millis(),
        }
    }

    pub fn text(&self) -> String {
        if !self.lines.is_empty() {
            self.lines.join("\n")
        } else if let Some(error) = &self.error {
            error.clone()
        } else {
            String::new()
        }
    }
}

/// Inputs for one quota query.
#[derive(Clone, Debug, Default)]
pub struct QuotaQueryConfig {
    pub cdp_url: String,
    /// API endpoint URL or page URL.
    pub url: String,
    /// Optional bearer token.
    pub token: String,
    /// Whether AI parsing (and script solidification) is allowed for CDP queries.
    pub ai_parse: bool,
    /// Previously solidified parsing script for this provider.
    pub script: Option<String>,
    /// Ignore the existing script and ask the model to generate a new one.
    pub regenerate_script: bool,
}

/// Outcome of a quota query.
pub struct QuotaQueryResult {
    pub report: QuotaReport,
    /// Set when the AI generated a new parsing script that should be persisted.
    pub new_script: Option<String>,
}

struct CacheEntry {
    at: Instant,
    report: QuotaReport,
}

static CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns the cached report for `url` from `source` if it is still fresh
/// (younger than [`CACHE_TTL`]).
pub fn cached_report(url: &str, source: &str) -> Option<QuotaReport> {
    let key = cache_key(url, source);
    let cache = CACHE.lock();
    cache.get(&key).and_then(|entry| {
        if entry.at.elapsed() < CACHE_TTL {
            Some(entry.report.clone())
        } else {
            None
        }
    })
}

/// Returns the newest cached report for `url` from either source, even if it
/// is older than [`CACHE_TTL`], so the UI can keep showing the last result.
pub fn best_cached_report(url: &str) -> Option<QuotaReport> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let cache = CACHE.lock();
    ["http", "cdp"]
        .iter()
        .filter_map(|source| cache.get(&cache_key(url, source)))
        .map(|entry| entry.report.clone())
        .max_by_key(|report| report.fetched_at_ms)
}

pub fn clear_cached_report() {
    CACHE.lock().clear();
}

fn cache_key(url: &str, source: &str) -> String {
    format!("{source}|{}", url.trim())
}

fn store_cached(url: &str, source: &str, report: &QuotaReport) {
    CACHE.lock().insert(
        cache_key(url, source),
        CacheEntry {
            at: Instant::now(),
            report: report.clone(),
        },
    );
}

/// Queries the configured usage/quota endpoint and caches the result for
/// [`CACHE_TTL`] seconds. Never fails: errors are returned inside the report.
pub async fn query_quota(
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    config: QuotaQueryConfig,
    via_cdp: bool,
    model: Option<LanguageModel>,
    cx: Option<&AsyncApp>,
) -> QuotaQueryResult {
    let source = if via_cdp { "cdp" } else { "http" };
    let url = config.url.trim().to_string();
    if url.is_empty() {
        return QuotaQueryResult {
            report: QuotaReport::error(source, t!("agent.quota.not_configured").to_string()),
            new_script: None,
        };
    }

    if !config.regenerate_script
        && let Some(report) = cached_report(&url, source)
    {
        return QuotaQueryResult {
            report,
            new_script: None,
        };
    }

    let result = if via_cdp {
        query_via_cdp(http_client, &config, &url, model, cx, &executor).await
    } else {
        query_via_http(http_client, &url, &config.token).await
    };

    let (report, new_script) = match result {
        Ok(outcome) => outcome,
        Err(error) => (QuotaReport::error(source, format!("{error:#}")), None),
    };
    store_cached(&url, source, &report);
    QuotaQueryResult { report, new_script }
}

async fn query_via_http(
    http_client: Arc<dyn HttpClient>,
    url: &str,
    token: &str,
) -> Result<(QuotaReport, Option<String>)> {
    let mut builder = Request::builder()
        .uri(url)
        .header("Accept", "application/json");
    if !token.trim().is_empty() {
        builder = builder.header("Authorization", format!("Bearer {}", token.trim()));
    }
    let request = builder
        .body(AsyncBody::default())
        .context("invalid usage quota URL")?;
    let mut response = http_client
        .send(request)
        .await
        .with_context(|| format!("failed to request {url}"))?;
    let status = response.status().as_u16();
    let headers = collect_headers(response.headers());
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .context("failed to read the usage quota response")?;
    let body = String::from_utf8_lossy(&body);
    Ok((interpret_response("http", status, &headers, &body), None))
}

fn collect_headers(headers: &http_client::http::HeaderMap) -> BTreeMap<String, String> {
    let mut collected = BTreeMap::new();
    for (name, value) in headers {
        if let Ok(value) = value.to_str() {
            collected.insert(name.as_str().to_ascii_lowercase(), value.to_string());
        }
    }
    collected
}

#[derive(Deserialize)]
struct CdpFetchResponse {
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PageJsonSample {
    url: String,
    body: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PageSample {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    resources: Vec<String>,
    #[serde(default)]
    json: Vec<PageJsonSample>,
    #[serde(default)]
    error: Option<String>,
}

async fn query_via_cdp(
    http_client: Arc<dyn HttpClient>,
    config: &QuotaQueryConfig,
    url: &str,
    model: Option<LanguageModel>,
    cx: Option<&AsyncApp>,
    executor: &BackgroundExecutor,
) -> Result<(QuotaReport, Option<String>)> {
    let cx = cx.context("CDP 查询需要界面上下文")?;
    let tokio = cx.update(|cx| gpui_tokio::Tokio::handle(cx));
    let cdp_url = config.cdp_url.trim_end_matches('/').to_string();
    let parsed = url::Url::parse(url).context("invalid usage quota URL")?;
    let origin = parsed.origin().ascii_serialization();

    let targets = list_targets(http_client.as_ref(), &cdp_url).await?;
    let existing = targets
        .iter()
        .find(|target| target.url == url || target.url.starts_with(url))
        .or_else(|| {
            targets
                .iter()
                .find(|target| target.url.starts_with(&origin))
        });
    let mut session = if let Some(ws_url) = existing.and_then(|target| target.ws_url.clone()) {
        CdpSession::connect(&ws_url, executor.clone(), &tokio).await?
    } else {
        let browser_ws = browser_websocket_url(http_client.as_ref(), &cdp_url).await?;
        let mut browser = CdpSession::connect(&browser_ws, executor.clone(), &tokio).await?;
        let result = browser
            .call("Target.createTarget", serde_json::json!({ "url": url }))
            .await?;
        let target_id = result
            .get("targetId")
            .and_then(|id| id.as_str())
            .context("CDP Target.createTarget returned no targetId")?
            .to_string();
        browser_for_target(http_client.as_ref(), &cdp_url, &target_id, executor, &tokio).await?
    };
    wait_for_ready(&mut session, Duration::from_secs(10), executor)
        .await
        .ok();

    // 1. Direct fetch of the configured URL in the page context (API endpoints).
    if let Ok(direct) = fetch_in_page(&mut session, url, &config.token).await {
        let body_trimmed = direct.body.trim();
        if looks_like_json(body_trimmed) {
            let report = interpret_response(
                "cdp",
                direct.status.unwrap_or(200),
                &direct.headers,
                &direct.body,
            );
            if !report.lines.is_empty() || report.error.is_some() {
                return Ok((report, None));
            }
        }
    }

    // 2. Collect the page sample (rendered text + candidate JSON responses).
    executor.timer(Duration::from_millis(600)).await;
    let sample = collect_page_sample(&mut session).await?;
    if let Some(error) = &sample.error {
        bail!("could not read the browser page: {error}");
    }

    // 3. AI parsing (generate / reuse a solidified script).
    let mut new_script: Option<String> = None;
    let mut script_to_run = if config.regenerate_script {
        None
    } else {
        config
            .script
            .clone()
            .filter(|script| !script.trim().is_empty())
    };
    let can_use_ai = config.ai_parse && model.is_some();
    if can_use_ai && script_to_run.is_none() {
        match generate_script_with_model(model.as_ref().unwrap(), &sample, cx).await {
            Ok(script) => {
                script_to_run = Some(script.clone());
                new_script = Some(script);
            }
            Err(error) => {
                log::warn!("failed to generate quota parsing script: {error:#}");
            }
        }
    }
    if let Some(script) = script_to_run.clone() {
        match run_script_in_page(&mut session, &script, &sample).await {
            Ok(output) => {
                if let Some(lines) = report_lines_from_script_output(&output) {
                    let report = QuotaReport {
                        ok: true,
                        source: if new_script.is_some() {
                            "cdp-ai".to_string()
                        } else {
                            "cdp-script".to_string()
                        },
                        lines,
                        raw: String::new(),
                        error: None,
                        fetched_at_ms: now_millis(),
                    };
                    return Ok((report, new_script));
                }
            }
            Err(error) => {
                log::warn!("quota parsing script failed: {error:#}");
            }
        }
        // The existing script failed; if we have not already regenerated it, try once.
        if can_use_ai && new_script.is_none() {
            if let Ok(script) =
                generate_script_with_model(model.as_ref().unwrap(), &sample, cx).await
            {
                match run_script_in_page(&mut session, &script, &sample).await {
                    Ok(output) => {
                        if let Some(lines) = report_lines_from_script_output(&output) {
                            let report = QuotaReport {
                                ok: true,
                                source: "cdp-ai".to_string(),
                                lines,
                                raw: String::new(),
                                error: None,
                                fetched_at_ms: now_millis(),
                            };
                            return Ok((report, Some(script)));
                        }
                    }
                    Err(error) => {
                        log::warn!("regenerated quota parsing script failed: {error:#}");
                    }
                }
            }
        }
    }

    // 4. Built-in parsing of the collected sample.
    let mut lines = Vec::new();
    for candidate in &sample.json {
        let parsed = interpret_response("cdp", 200, &BTreeMap::new(), &candidate.body);
        if !parsed.lines.is_empty() {
            lines = parsed.lines;
            break;
        }
    }
    if !lines.is_empty() {
        return Ok((
            QuotaReport {
                ok: true,
                source: "cdp-json".to_string(),
                lines,
                raw: truncate_chars(&sample.text, RAW_LIMIT),
                error: None,
                fetched_at_ms: now_millis(),
            },
            new_script,
        ));
    }

    let mut dom_lines = parse_dom_text(&sample.text);
    dom_lines.truncate(MAX_LINES);
    if !dom_lines.is_empty() {
        return Ok((
            QuotaReport {
                ok: true,
                source: "cdp-page".to_string(),
                lines: dom_lines,
                raw: truncate_chars(&sample.text, RAW_LIMIT),
                error: None,
                fetched_at_ms: now_millis(),
            },
            new_script,
        ));
    }

    let snippet = sample.text.trim();
    let lines = if snippet.is_empty() {
        Vec::new()
    } else {
        vec![truncate_chars(snippet, 300)]
    };
    Ok((
        QuotaReport {
            ok: !lines.is_empty(),
            source: "cdp-page".to_string(),
            lines,
            raw: truncate_chars(&sample.text, RAW_LIMIT),
            error: None,
            fetched_at_ms: now_millis(),
        },
        new_script,
    ))
}

fn looks_like_json(body: &str) -> bool {
    let trimmed = body.trim_start();
    trimmed.starts_with('{') || trimmed.starts_with('[')
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

async fn fetch_in_page(
    session: &mut CdpSession,
    url: &str,
    token: &str,
) -> Result<CdpFetchResponse> {
    let url_json = serde_json::to_string(url)?;
    let token_json = serde_json::to_string(token.trim())?;
    let script = format!(
        "(async () => {{
            try {{
                const headers = {{ Accept: 'application/json' }};
                const token = {token_json};
                if (token) headers['Authorization'] = 'Bearer ' + token;
                const response = await fetch({url_json}, {{ credentials: 'include', headers }});
                const headerEntries = {{}};
                response.headers.forEach((value, key) => {{ headerEntries[key.toLowerCase()] = value; }});
                const body = await response.text();
                return JSON.stringify({{ status: response.status, headers: headerEntries, body }});
            }} catch (error) {{
                return JSON.stringify({{ error: String(error) }});
            }}
        }})()"
    );
    let value = session.evaluate_value(&script).await?;
    let text = match value {
        Value::String(text) => text,
        other => other.to_string(),
    };
    let response: CdpFetchResponse =
        serde_json::from_str(&text).context("unexpected response from the in-browser fetch")?;
    if let Some(error) = response.error {
        bail!("in-browser fetch failed: {error}");
    }
    Ok(response)
}

const COLLECT_PAGE_SCRIPT: &str = r#"
(async () => {
  try {
    const MAX_TEXT = 20000;
    const MAX_RESOURCES = 40;
    const MAX_JSON = 8;
    const MAX_BODY = 100000;
    const text = (document.body ? document.body.innerText : '').slice(0, MAX_TEXT);
    const entries = performance.getEntriesByType('resource') || [];
    const names = [];
    const seen = new Set();
    for (const entry of entries) {
      const name = entry.name;
      if (!name || seen.has(name)) continue;
      if (!/^https?:/i.test(name)) continue;
      if (/\.(png|jpe?g|gif|webp|svg|css|woff2?|ttf|ico|mp4|js|mjs|map)(\?|$)/i.test(name)) continue;
      seen.add(name);
      names.push(name);
      if (names.length >= MAX_RESOURCES) break;
    }
    const keywords = /(quota|usage|pool|balance|limit|plan|token|billing|subscription|account|credit|grant|window|stat|remaining)/i;
    const candidates = names.filter((name) => keywords.test(name)).concat(names.filter((name) => !keywords.test(name)));
    const json = [];
    for (const url of candidates) {
      if (json.length >= MAX_JSON) break;
      try {
        const response = await fetch(url, { credentials: 'include', headers: { Accept: 'application/json' } });
        if (!response.ok) continue;
        const contentType = response.headers.get('content-type') || '';
        const body = await response.text();
        if (body.length > MAX_BODY) continue;
        const trimmed = body.trim();
        if (!(contentType.includes('json') || trimmed.startsWith('{') || trimmed.startsWith('['))) continue;
        try { JSON.parse(trimmed); } catch (e) { continue; }
        json.push({ url: url, body: trimmed });
      } catch (e) {}
    }
    return JSON.stringify({
      title: document.title || '',
      url: location.href,
      text: text,
      resources: names,
      json: json,
    });
  } catch (error) {
    return JSON.stringify({ error: String(error) });
  }
})()
"#;

async fn collect_page_sample(session: &mut CdpSession) -> Result<PageSample> {
    let value = session.evaluate_value(COLLECT_PAGE_SCRIPT).await?;
    let text = match value {
        Value::String(text) => text,
        other => other.to_string(),
    };
    let mut sample: PageSample =
        serde_json::from_str(&text).context("unexpected response from page collection")?;
    sample.text = truncate_chars(&sample.text, SAMPLE_TEXT_LIMIT);
    sample.json.truncate(SAMPLE_JSON_COUNT_LIMIT);
    for candidate in &mut sample.json {
        candidate.body = truncate_chars(&candidate.body, SAMPLE_JSON_BODY_LIMIT);
    }
    Ok(sample)
}

const FORBIDDEN_SCRIPT_TOKENS: [&str; 22] = [
    "fetch",
    "xmlhttprequest",
    "document",
    "window",
    "localstorage",
    "sessionstorage",
    "eval",
    "function(",
    "websocket",
    "navigator",
    "location",
    "cookie",
    "indexeddb",
    "postmessage",
    "globalthis",
    "require",
    "import",
    "settimeout",
    "setinterval",
    "xmlhttprequest",
    "worker",
    "prototype",
];

/// Rejects scripts that try to access the page, network, or dynamic code
/// evaluation. String literals are stripped first so pool labels like
/// "5h window" do not trigger the check.
pub fn validate_script(script: &str) -> Result<()> {
    if script.trim().is_empty() {
        bail!("parsing script is empty");
    }
    if script.len() > 20_000 {
        bail!("parsing script is too long");
    }
    static STRING_LITERAL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"'([^'\\]|\\.)*'|"([^"\\]|\\.)*"|`([^`\\]|\\.)*`"#).unwrap());
    let stripped = STRING_LITERAL.replace_all(script, "\"\"").to_lowercase();
    for token in FORBIDDEN_SCRIPT_TOKENS {
        if stripped.contains(token) {
            bail!("parsing script uses a forbidden construct ({token})");
        }
    }
    Ok(())
}

fn strip_code_fences(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let after = after
            .strip_prefix("javascript")
            .or_else(|| after.strip_prefix("js"))
            .unwrap_or(after);
        let after = after.trim_start_matches('\n');
        if let Some(end) = after.rfind("```") {
            return after[..end].trim().to_string();
        }
        return after.trim().to_string();
    }
    trimmed.to_string()
}

const SCRIPT_PROMPT_PREFIX: &str = r#"You are helping a desktop IDE extract usage/quota information from a web page captured from a logged-in browser tab.

You receive a JSON sample with these fields:
- url: the page URL
- title: the page title
- text: the visible page text (truncated)
- json: an array of JSON responses (each {url, body}) that the page loaded

Write a JavaScript parsing script that, given a variable `input` with the same fields (input.text, input.json, input.url, input.title), returns an object of this shape:
{
  "windows": [
    { "name": "label shown on the page", "limit": 120000, "used": 13500, "remaining": 106500, "reset_at": "2027-01-02T22:34:00+08:00" }
  ],
  "balance": 1049817,
  "lines": ["optional extra display lines"]
}

Rules:
- Output ONLY JavaScript code. No markdown fences, no explanations.
- The code runs inside a function body with `input` in scope; finish with `return {...}`.
- Pure computation only: do not use fetch, XMLHttpRequest, document, window, localStorage, sessionStorage, eval, Function, import, require, WebSocket, navigator, location, cookie.
- Prefer parsing input.json when it contains the quota data (use JSON.parse on candidate.body); otherwise parse input.text.
- Numbers must be plain numbers (strip thousands separators). Use the labels/pool names shown on the page as `name`. Include reset times when present.
- Return every quota window/pool you can find (for example short-term and weekly windows, per-pool balances).

Page sample:
"#;

async fn generate_script_with_model(
    model: &LanguageModel,
    sample: &PageSample,
    cx: &AsyncApp,
) -> Result<String> {
    let mut sample_for_model = sample.clone();
    sample_for_model.text = truncate_chars(&sample.text, 8000);
    let mut total_json_chars = 0usize;
    for candidate in &mut sample_for_model.json {
        let budget = 6000usize.saturating_sub(total_json_chars.min(6000));
        candidate.body = truncate_chars(&candidate.body, budget.max(500));
        total_json_chars += candidate.body.len();
    }
    let sample_json = serde_json::to_string_pretty(&sample_for_model)?;
    let prompt = format!("{SCRIPT_PROMPT_PREFIX}{sample_json}\n");
    let request = LanguageModelRequest {
        thread_id: None,
        intent: None,
        temperature: Some(0.0),
        max_output_tokens: Some(2048),
        messages: vec![LanguageModelRequestMessage {
            role: Role::User,
            content: vec![prompt.into()],
            cache: false,
            reasoning_details: None,
        }],
        ..Default::default()
    };
    let text = complete_text(model.clone(), request, cx).await?;
    let script = strip_code_fences(&text);
    validate_script(&script)?;
    Ok(script)
}

/// Runs a single one-shot completion and returns the concatenated text.
async fn complete_text(
    model: LanguageModel,
    request: LanguageModelRequest,
    cx: &AsyncApp,
) -> Result<String> {
    let provider = cx
        .update(|cx| LanguageModelRegistry::read_global(cx).provider_for_model(&model))
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut events = provider
        .stream_completion(&model, request, cx)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut text = String::new();
    while let Some(event) = events.next().await {
        match event {
            Ok(LanguageModelCompletionEvent::Text(chunk)) => text.push_str(&chunk),
            Ok(_) => {}
            Err(error) => return Err(anyhow::anyhow!("{error}")),
        }
    }
    Ok(text)
}

async fn run_script_in_page(
    session: &mut CdpSession,
    script: &str,
    sample: &PageSample,
) -> Result<Value> {
    validate_script(script)?;
    let mut sample_for_script = sample.clone();
    sample_for_script.text = truncate_chars(&sample.text, SAMPLE_TEXT_LIMIT);
    let input_json = serde_json::to_string(&sample_for_script)?;
    let script_json = serde_json::to_string(script)?;
    let wrapper = format!(
        "(() => {{
            const input = {input_json};
            const source = {script_json};
            try {{
                let result;
                try {{
                    result = new Function('input', source)(input);
                }} catch (firstError) {{
                    result = new Function('input', 'return (' + source + ')')(input);
                }}
                return JSON.stringify({{ ok: true, result: result }});
            }} catch (error) {{
                return JSON.stringify({{ ok: false, error: String(error && error.message || error) }});
            }}
        }})()"
    );
    let value = session.evaluate_value(&wrapper).await?;
    let text = match value {
        Value::String(text) => text,
        other => other.to_string(),
    };
    let outcome: Value =
        serde_json::from_str(&text).context("unexpected response from the parsing script")?;
    if outcome.get("ok").and_then(|ok| ok.as_bool()) != Some(true) {
        let message = outcome
            .get("error")
            .and_then(|error| error.as_str())
            .unwrap_or("unknown error");
        bail!("parsing script failed: {message}");
    }
    Ok(outcome.get("result").cloned().unwrap_or(Value::Null))
}

/// Converts the output of a parsing script into display lines. Returns `None`
/// when the output does not contain any usable quota information.
pub fn report_lines_from_script_output(output: &Value) -> Option<Vec<String>> {
    let now = now_seconds();
    let mut lines = Vec::new();
    let mut push_unique = |line: String| {
        if !line.trim().is_empty() && !lines.contains(&line) && lines.len() < MAX_LINES {
            lines.push(line);
        }
    };

    match output {
        Value::Object(map) => {
            if let Some(Value::Array(windows)) = map.get("windows") {
                for window in windows {
                    if let Value::Object(window_map) = window
                        && let Some(line) = format_window(window_map, None, now)
                    {
                        push_unique(line);
                    }
                }
            }
            if let Some(balance) = map.get("balance").and_then(scalar_value) {
                push_unique(t!("agent.quota.balance_line", value = balance).to_string());
            }
            if let Some(Value::Array(extra)) = map.get("lines") {
                for line in extra {
                    if let Some(line) = line.as_str() {
                        push_unique(line.to_string());
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Value::Object(item_map) = item
                    && let Some(line) = format_window(item_map, None, now)
                {
                    push_unique(line);
                }
            }
        }
        _ => {}
    }

    (!lines.is_empty()).then_some(lines)
}

/// Parses rendered page text for common quota layouts, such as
/// `5h 窗口可用 106,505 / 120,000` or `周额度 1,200,000`.
pub fn parse_dom_text(text: &str) -> Vec<String> {
    static RATIO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)([0-9][0-9,]*(?:\.[0-9]+)?)\s*/\s*([0-9][0-9,]*(?:\.[0-9]+)?)").unwrap()
    });
    static LABELED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(周额度|日额度|月额度|总余额|积分额度|活动固定积分|下次重置|最近一次到期|本周余额|可用模型|窗口重置|重置时间)\s*[:：]?\s*([^\n]{1,40})").unwrap()
    });
    static POOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([^\s\n]{2,24}积分池)").unwrap());

    let mut lines: Vec<String> = Vec::new();
    let mut push_unique = |line: String| {
        if !line.trim().is_empty() && !lines.contains(&line) && lines.len() < MAX_LINES {
            lines.push(line);
        }
    };

    let pools: Vec<(usize, String)> = POOL
        .captures_iter(text)
        .filter_map(|captures| {
            let name = captures.get(1)?.as_str().trim().to_string();
            let start = captures.get(1)?.start();
            (!name.is_empty()).then_some((start, name))
        })
        .collect();

    for captures in RATIO.captures_iter(text) {
        let Some(remaining_match) = captures.get(1) else {
            continue;
        };
        let Some(limit_match) = captures.get(2) else {
            continue;
        };
        let Some(remaining) = parse_number(remaining_match.as_str()) else {
            continue;
        };
        let Some(limit) = parse_number(limit_match.as_str()) else {
            continue;
        };
        if limit < 100.0 || remaining > limit * 1.5 {
            continue;
        }
        let match_start = captures.get(0).map(|m| m.start()).unwrap_or(0);
        let context_start = text[..match_start]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let context = &text[context_start..match_start];
        let window = if context.contains("5h")
            || context.contains("5 h")
            || context.contains("5小时")
            || context.contains("5 小时")
        {
            "5h 窗口"
        } else if context.contains('周') {
            "周额度"
        } else if context.contains('月') {
            "月额度"
        } else if context.contains('日') || context.contains("今天") || context.contains("今日")
        {
            "日额度"
        } else {
            "额度"
        };
        let pool = pools
            .iter()
            .rev()
            .find(|(start, _)| *start <= match_start)
            .map(|(_, name)| name.clone());
        let name = match pool {
            Some(pool) => format!("{pool} · {window}"),
            None => window.to_string(),
        };
        let line = t!(
            "agent.quota.window_line",
            name = name,
            remaining = format_number(remaining),
            limit = format_number(limit)
        )
        .to_string();
        push_unique(line);
    }

    for captures in LABELED.captures_iter(text) {
        let label = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
        let value = captures
            .get(2)
            .map(|m| m.as_str().trim().trim_end_matches(['|', '·']).trim())
            .unwrap_or_default();
        if value.is_empty() {
            continue;
        }
        let value: String = value.chars().take(40).collect();
        push_unique(format!("{label}：{value}"));
    }

    lines
}

fn parse_number(text: &str) -> Option<f64> {
    text.replace(',', "").trim().parse::<f64>().ok()
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn now_seconds() -> i64 {
    now_millis() / 1000
}

/// Turns a raw HTTP response into a human-readable quota report.
pub fn interpret_response(
    source: &str,
    status: u16,
    headers: &BTreeMap<String, String>,
    body: &str,
) -> QuotaReport {
    let now = now_seconds();
    let mut lines = Vec::new();
    let trimmed = body.trim();

    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        if let Value::Object(map) = &value {
            collect_limits_pair_lines(map, &mut lines);
        }
        collect_quota_lines(&value, &mut lines, now, 0);
    }

    if lines.is_empty() {
        collect_rate_limit_header_lines(headers, &mut lines);
    }

    if (status == 429 || status == 503)
        && let Some(retry) = headers.get("retry-after")
    {
        let retry_line = match parse_retry_after(retry, now) {
            Some(seconds) => t!(
                "agent.quota.rate_limited",
                status = status,
                duration = format_duration(seconds)
            )
            .to_string(),
            None => t!("agent.quota.rate_limited_unknown", status = status).to_string(),
        };
        if !lines.iter().any(|line| line == &retry_line) {
            lines.insert(0, retry_line);
        }
    }

    let mut error = None;
    if !(200..300).contains(&status) && lines.is_empty() {
        error = Some(t!("agent.quota.http_error", status = status).to_string());
    }

    if lines.is_empty() && error.is_none() {
        if trimmed.is_empty() {
            error = Some(t!("agent.quota.empty_response").to_string());
        } else {
            let snippet: String = trimmed.chars().take(300).collect();
            lines.push(snippet);
        }
    }

    let raw: String = trimmed.chars().take(RAW_LIMIT).collect();
    QuotaReport {
        ok: (200..300).contains(&status) && error.is_none(),
        source: source.to_string(),
        lines,
        raw,
        error,
        fetched_at_ms: now_millis(),
    }
}

const LIMIT_KEYS: [&str; 6] = ["limit", "total", "max", "quota", "capacity", "allocation"];
const USED_KEYS: [&str; 5] = ["used", "consumed", "usage", "spent", "current"];
const REMAINING_KEYS: [&str; 5] = ["remaining", "left", "available", "balance", "remain"];
const RESET_KEYS: [&str; 8] = [
    "reset_at",
    "resets_at",
    "reset_time",
    "reset",
    "expires_at",
    "expire_at",
    "renew_at",
    "renewal_at",
];
const BALANCE_KEYS: [&str; 8] = [
    "grant_balance",
    "balance",
    "credits",
    "credit",
    "remaining_credits",
    "points",
    "quota_balance",
    "token_balance",
];
const NAME_KEYS: [&str; 6] = ["name", "label", "title", "window", "period", "id"];

/// Handles responses shaped like `{"limits": {"requests_per_day": N, ...},
/// "today": {"requests": n, ...}}` (for example vLLM-style gateways), pairing
/// each `limits.<metric>_per_<window>` entry with the matching used count from
/// `today` / `usage` / `used` / `current`.
fn collect_limits_pair_lines(
    map: &serde_json::Map<String, Value>,
    lines: &mut Vec<String>,
) -> bool {
    let Some(Value::Object(limits)) = map.get("limits") else {
        return false;
    };
    let used_sources: Vec<&serde_json::Map<String, Value>> =
        ["today", "usage", "used", "current", "day"]
            .iter()
            .filter_map(|key| map.get(*key).and_then(|value| value.as_object()))
            .collect();
    let mut produced = false;
    for (key, value) in limits {
        let Some(limit) = value.as_f64() else {
            continue;
        };
        let lower = key.to_ascii_lowercase();
        let (metric, window) = split_metric_window(&lower);
        if metric.is_empty() {
            continue;
        }
        let used = used_sources
            .iter()
            .find_map(|source| source.get(&metric).and_then(|value| value.as_f64()));
        let name = if window.is_empty() {
            metric.clone()
        } else {
            format!("{metric} ({window})")
        };
        let line = match used {
            Some(used) => {
                let remaining = (limit - used).max(0.0);
                t!(
                    "agent.quota.window_line",
                    name = name,
                    remaining = format_number(remaining),
                    limit = format_number(limit)
                )
                .to_string()
            }
            None => t!(
                "agent.quota.window_limit_only",
                name = name,
                limit = format_number(limit)
            )
            .to_string(),
        };
        lines.push(line);
        produced = true;
    }
    produced
}

fn split_metric_window(key: &str) -> (String, String) {
    if let Some((metric, window)) = key.split_once("_per_") {
        return (
            metric.trim_matches('_').to_string(),
            window.trim_matches('_').to_string(),
        );
    }
    for suffix in ["_limit", "_max", "_quota", "_total"] {
        if let Some(metric) = key.strip_suffix(suffix) {
            return (metric.to_string(), String::new());
        }
    }
    (key.to_string(), String::new())
}

fn collect_quota_lines(value: &Value, lines: &mut Vec<String>, now: i64, depth: usize) {
    if depth > 4 || lines.len() >= MAX_LINES {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                if lines.len() >= MAX_LINES {
                    break;
                }
                if let Value::Object(map) = item
                    && let Some(line) = format_window(map, None, now)
                {
                    lines.push(line);
                } else {
                    collect_quota_lines(item, lines, now, depth + 1);
                }
            }
        }
        Value::Object(map) => {
            for (key, child) in map {
                if lines.len() >= MAX_LINES {
                    break;
                }
                let lower = key.to_ascii_lowercase();
                if BALANCE_KEYS.contains(&lower.as_str()) {
                    if let Some(scalar) = scalar_value(child) {
                        lines.push(t!("agent.quota.balance_line", value = scalar).to_string());
                        continue;
                    }
                }
                match child {
                    Value::Array(items) => {
                        for item in items {
                            if lines.len() >= MAX_LINES {
                                break;
                            }
                            if let Value::Object(item_map) = item
                                && let Some(line) = format_window(item_map, Some(key), now)
                            {
                                lines.push(line);
                            } else {
                                collect_quota_lines(item, lines, now, depth + 1);
                            }
                        }
                    }
                    Value::Object(child_map) => {
                        if let Some(line) = format_window(child_map, Some(key), now) {
                            lines.push(line);
                        } else {
                            collect_quota_lines(child, lines, now, depth + 1);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn format_window(
    map: &serde_json::Map<String, Value>,
    fallback_name: Option<&str>,
    now: i64,
) -> Option<String> {
    let limit = find_number(map, &LIMIT_KEYS);
    let used = find_number(map, &USED_KEYS);
    let remaining = find_number(map, &REMAINING_KEYS).or_else(|| match (limit, used) {
        (Some(limit), Some(used)) => Some((limit - used).max(0.0)),
        _ => None,
    });
    if limit.is_none() && used.is_none() && remaining.is_none() {
        return None;
    }

    let name = window_name(map, fallback_name);
    let mut line = match (remaining, limit) {
        (Some(remaining), Some(limit)) => t!(
            "agent.quota.window_line",
            name = name,
            remaining = format_number(remaining),
            limit = format_number(limit)
        )
        .to_string(),
        (Some(remaining), None) if used.is_none() => t!(
            "agent.quota.window_remaining_only",
            name = name,
            remaining = format_number(remaining)
        )
        .to_string(),
        (_, Some(limit)) => t!(
            "agent.quota.window_used_line",
            name = name,
            used = format_number(used.unwrap_or(0.0)),
            limit = format_number(limit)
        )
        .to_string(),
        _ => return None,
    };

    if let Some(reset_value) = find_value(map, &RESET_KEYS)
        && let Some(seconds) = reset_seconds(reset_value, now)
        && seconds > 0
    {
        line.push_str(
            &t!(
                "agent.quota.reset_suffix",
                duration = format_duration(seconds)
            )
            .to_string(),
        );
    }
    Some(line)
}

fn window_name(map: &serde_json::Map<String, Value>, fallback_name: Option<&str>) -> String {
    for key in NAME_KEYS {
        if let Some(value) = map.get(key).and_then(|value| value.as_str()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return prettify_window_name(trimmed);
            }
        }
    }
    match fallback_name {
        Some(name) if !name.trim().is_empty() => prettify_window_name(name),
        _ => t!("agent.quota.default_window").to_string(),
    }
}

fn prettify_window_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("window_")
        .or_else(|| trimmed.strip_prefix("window-"))
        .or_else(|| trimmed.strip_prefix("quota_"))
        .unwrap_or(trimmed);
    stripped.replace('_', " ")
}

fn find_value<'a>(map: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for (key, value) in map {
        let lower = key.to_ascii_lowercase();
        if keys.contains(&lower.as_str()) {
            return Some(value);
        }
    }
    None
}

fn find_number(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<f64> {
    find_value(map, keys).and_then(|value| match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    })
}

fn scalar_value(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) if !text.trim().is_empty() && text.len() <= 60 => {
            Some(text.trim().to_string())
        }
        _ => None,
    }
}

fn format_number(value: f64) -> String {
    if (value.fract()).abs() < 1e-9 {
        format!("{}", value as i64)
    } else {
        format!("{value:.2}")
    }
}

fn reset_seconds(value: &Value, now: i64) -> Option<i64> {
    match value {
        Value::Number(number) => {
            let raw = number.as_f64()?;
            if raw > 1_000_000_000_000.0 {
                Some((raw / 1000.0) as i64 - now)
            } else if raw > 1_000_000_000.0 {
                Some(raw as i64 - now)
            } else if raw > 0.0 {
                Some(raw as i64)
            } else {
                None
            }
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if let Ok(epoch) = trimmed.parse::<i64>() {
                if epoch > 1_000_000_000_000 {
                    return Some(epoch / 1000 - now);
                } else if epoch > 1_000_000_000 {
                    return Some(epoch - now);
                }
                return Some(epoch);
            }
            if let Ok(datetime) = DateTime::parse_from_rfc3339(trimmed) {
                return Some(datetime.timestamp() - now);
            }
            parse_relative_duration(trimmed)
        }
        _ => None,
    }
}

fn parse_relative_duration(text: &str) -> Option<i64> {
    let mut total = 0i64;
    let mut number = String::new();
    let mut matched = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            number.push(ch);
            continue;
        }
        let seconds_per_unit = match ch {
            'd' | 'D' => 86_400,
            'h' | 'H' => 3_600,
            'm' | 'M' => 60,
            's' | 'S' => 1,
            _ => {
                number.clear();
                continue;
            }
        };
        if !number.is_empty()
            && let Ok(value) = number.parse::<i64>()
        {
            total += value * seconds_per_unit;
            matched = true;
        }
        number.clear();
    }
    matched.then_some(total)
}

fn parse_retry_after(text: &str, now: i64) -> Option<i64> {
    let trimmed = text.trim();
    if let Ok(seconds) = trimmed.parse::<i64>() {
        return Some(seconds.max(0));
    }
    DateTime::parse_from_rfc2822(trimmed)
        .ok()
        .map(|datetime| (datetime.timestamp() - now).max(0))
        .or_else(|| {
            DateTime::parse_from_rfc3339(trimmed)
                .ok()
                .map(|datetime| (datetime.timestamp() - now).max(0))
        })
}

fn collect_rate_limit_header_lines(headers: &BTreeMap<String, String>, lines: &mut Vec<String>) {
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("x-ratelimit-")
            || lower.starts_with("ratelimit-")
            || lower.starts_with("x-quota-")
            || lower.starts_with("x-usage-")
        {
            lines.push(format!("{lower}: {}", value.trim()));
        }
    }
}

fn format_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        t!(
            "agent.quota.duration_days_hours",
            days = days,
            hours = hours
        )
        .to_string()
    } else if hours > 0 {
        t!(
            "agent.quota.duration_hours_minutes",
            hours = hours,
            minutes = minutes
        )
        .to_string()
    } else if minutes > 0 {
        t!("agent.quota.duration_minutes", minutes = minutes).to_string()
    } else {
        t!("agent.quota.duration_seconds", seconds = seconds).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        1_800_000_000
    }

    #[test]
    fn parses_window_pools_and_balance() {
        let body = r#"{
            "plan": "pro",
            "grant_balance": 1234,
            "pools": [
                { "window": "window_5h", "limit": 300, "used": 90, "remaining": 210, "reset_at": 1800003600 },
                { "window": "window_7d", "limit": 5000, "used": 1000, "reset_at": "2027-01-09T00:00:00Z" }
            ]
        }"#;
        let report = interpret_response("http", 200, &BTreeMap::new(), body);
        assert!(report.ok);
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.contains("210") && line.contains("300"))
        );
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.contains("4000") && line.contains("5000"))
        );
        assert!(report.lines.iter().any(|line| line.contains("1234")));
    }

    #[test]
    fn parses_rate_limit_headers_and_retry_after() {
        let mut headers = BTreeMap::new();
        headers.insert(
            "x-ratelimit-remaining-requests".to_string(),
            "42".to_string(),
        );
        let report = interpret_response("http", 200, &headers, "");
        assert!(report.lines.iter().any(|line| line.contains("42")));

        let mut headers = BTreeMap::new();
        headers.insert("retry-after".to_string(), "120".to_string());
        let report = interpret_response("http", 429, &headers, "");
        assert!(!report.ok);
        assert!(report.lines.iter().any(|line| line.contains("429")));
    }

    #[test]
    fn parses_relative_reset_durations() {
        assert_eq!(parse_relative_duration("5h"), Some(18_000));
        assert_eq!(parse_relative_duration("1d2h"), Some(93_600));
        assert_eq!(parse_relative_duration("30m"), Some(1_800));
        assert_eq!(parse_relative_duration("soon"), None);
        assert_eq!(reset_seconds(&Value::from(now() + 60), now()), Some(60));
    }

    #[test]
    fn parses_limits_today_pair_shape() {
        let body = r#"{
            "limits": { "requests_per_day": 2000000, "tokens_per_day": 10000000000 },
            "today": { "requests": 3, "tokens": 0 }
        }"#;
        let report = interpret_response("http", 200, &BTreeMap::new(), body);
        assert!(report.ok);
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.contains("1999997") && line.contains("2000000")),
            "{:?}",
            report.lines
        );
        assert!(
            report.lines.iter().any(|line| line.contains("10000000000")),
            "{:?}",
            report.lines
        );
    }

    #[test]
    fn falls_back_to_plain_text() {
        let report = interpret_response("cdp", 200, &BTreeMap::new(), "hello quota");
        assert!(report.ok);
        assert_eq!(report.lines, vec!["hello quota".to_string()]);
    }

    #[test]
    fn parses_rendered_quota_page_text() {
        let text = "积分额度\n通用积分池\n周期刷新·本周余额\n1,049,817\n5h 窗口可用 106,505 / 120,000 88.8%\n周额度 1,200,000\n下次重置 1月6日 09:34\n活动固定积分\n1,200,000\n最近一次到期 2027-01-30\nFlash-Lite专属积分池\n5h 窗口可用 120,000 / 120,000 100.0%";
        let lines = parse_dom_text(text);
        assert!(
            lines.iter().any(|line| line.contains("106505")
                && line.contains("120000")
                && line.contains("5h")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Flash-Lite") && line.contains("120000")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("周额度") && line.contains("1,200,000")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("下次重置")),
            "{lines:?}"
        );
    }

    #[test]
    fn validates_scripts() {
        assert!(
            validate_script(
                "const data = JSON.parse(input.json[0].body); return { lines: [String(data)] };"
            )
            .is_ok()
        );
        assert!(validate_script("const pool = '5h window'; return { lines: [pool] };").is_ok());
        assert!(validate_script("return fetch('https://example.com');").is_err());
        assert!(validate_script("return { lines: [document.title] };").is_err());
    }

    #[test]
    fn converts_script_output_to_lines() {
        let output = serde_json::json!({
            "windows": [
                { "name": "通用积分池 5h", "limit": 120000, "used": 13495, "remaining": 106505, "reset_at": 1800003600 }
            ],
            "balance": 1049817,
            "lines": ["周额度：1,200,000"]
        });
        let lines = report_lines_from_script_output(&output).unwrap();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("106505") && line.contains("120000")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("1049817")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("周额度")),
            "{lines:?}"
        );
        assert!(report_lines_from_script_output(&serde_json::json!({})).is_none());
    }

    #[test]
    fn strips_code_fences() {
        assert_eq!(
            strip_code_fences("```js\nreturn {lines: []};\n```"),
            "return {lines: []};"
        );
        assert_eq!(
            strip_code_fences("return {lines: []};"),
            "return {lines: []};"
        );
    }
}
