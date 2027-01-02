//! Generic usage/quota querying for the configured provider endpoint.
//!
//! Users can configure `agent.usage_quota_url` (and an optional
//! `agent.usage_quota_token`) pointing at whatever usage or quota endpoint
//! their provider exposes. Two query paths are supported:
//!
//! - **HTTP**: a direct `GET` from Zed, with `Authorization: Bearer <token>`
//!   when a token is configured.
//! - **CDP**: the request is executed inside a tab of the already-running
//!   browser (see `agent.browser_cdp_url`), so endpoints that authenticate via
//!   the browser's logged-in cookies work without copying any token.
//!
//! Responses are parsed generically: JSON objects/arrays with
//! `limit`/`used`/`remaining`/`reset_at` windows, balance-style fields,
//! rate-limit headers, `Retry-After` on 429/503, and finally a raw-text
//! fallback. Results are cached for [`CACHE_TTL`] seconds.

use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};
use chrono::DateTime;
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, Request};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zed_i18n::t;

use crate::tools::browser_tool::{
    CdpSession, browser_for_target, browser_websocket_url, list_targets, wait_for_ready,
};

const CACHE_TTL: Duration = Duration::from_secs(60);
const RAW_LIMIT: usize = 4000;
const MAX_LINES: usize = 24;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaReport {
    pub ok: bool,
    /// `"http"` or `"cdp"`.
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

/// Queries the configured usage/quota endpoint and caches the result for
/// [`CACHE_TTL`] seconds. Never fails: errors are returned inside the report.
pub async fn query_quota(
    http_client: std::sync::Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    cdp_url: &str,
    url: &str,
    token: &str,
    via_cdp: bool,
) -> QuotaReport {
    let source = if via_cdp { "cdp" } else { "http" };
    let url = url.trim();
    if url.is_empty() {
        return QuotaReport::error(source, t!("agent.quota.not_configured").to_string());
    }
    let key = cache_key(url, source);
    if let Some(report) = cached_report(url, source) {
        return report;
    }

    let result = if via_cdp {
        query_via_cdp(http_client, cdp_url, url, token, executor).await
    } else {
        query_via_http(http_client, url, token).await
    };

    let report = match result {
        Ok(report) => report,
        Err(error) => QuotaReport::error(source, format!("{error:#}")),
    };
    CACHE.lock().insert(
        key,
        CacheEntry {
            at: Instant::now(),
            report: report.clone(),
        },
    );
    report
}

async fn query_via_http(
    http_client: std::sync::Arc<dyn HttpClient>,
    url: &str,
    token: &str,
) -> Result<QuotaReport> {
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
    Ok(interpret_response("http", status, &headers, &body))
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

async fn query_via_cdp(
    http_client: std::sync::Arc<dyn HttpClient>,
    cdp_url: &str,
    url: &str,
    token: &str,
    executor: BackgroundExecutor,
) -> Result<QuotaReport> {
    let cdp_url = cdp_url.trim_end_matches('/').to_string();
    let parsed = url::Url::parse(url).context("invalid usage quota URL")?;
    let origin = parsed.origin().ascii_serialization();

    let targets = list_targets(http_client.as_ref(), &cdp_url).await?;
    let mut session = if let Some(target) = targets
        .iter()
        .find(|target| target.url.starts_with(&origin))
        .and_then(|target| target.ws_url.clone())
    {
        CdpSession::connect(&target, executor.clone()).await?
    } else {
        let browser_ws = browser_websocket_url(http_client.as_ref(), &cdp_url).await?;
        let mut browser = CdpSession::connect(&browser_ws, executor.clone()).await?;
        let result = browser
            .call(
                "Target.createTarget",
                serde_json::json!({ "url": format!("{origin}/") }),
            )
            .await?;
        let target_id = result
            .get("targetId")
            .and_then(|id| id.as_str())
            .context("CDP Target.createTarget returned no targetId")?
            .to_string();
        browser_for_target(http_client.as_ref(), &cdp_url, &target_id, &executor).await?
    };
    wait_for_ready(&mut session, Duration::from_secs(10), &executor)
        .await
        .ok();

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
    let status = response.status.unwrap_or(0);
    Ok(interpret_response(
        "cdp",
        status,
        &response.headers,
        &response.body,
    ))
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
}
