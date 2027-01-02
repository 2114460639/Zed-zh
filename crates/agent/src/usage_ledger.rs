//! Local token-usage ledger.
//!
//! Every completion request that reports token usage is appended here so the UI
//! can show how many tokens were spent today, over the last seven days, and in
//! the current app session. Data is stored as a small JSON file in Zed's data
//! directory (`usage_ledger.json`) and pruned after [`RETENTION_DAYS`] days.

use std::{collections::BTreeMap, path::PathBuf, sync::LazyLock};

use chrono::{Duration as ChronoDuration, Local};
use language_model::TokenUsage;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

const LEDGER_VERSION: u32 = 1;
const RETENTION_DAYS: i64 = 60;

fn default_version() -> u32 {
    LEDGER_VERSION
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
}

impl UsageTotals {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_creation_input_tokens
            + self.cache_read_input_tokens
    }

    pub fn is_empty(&self) -> bool {
        self.requests == 0 && self.total_tokens() == 0
    }

    fn add_usage(&mut self, usage: &TokenUsage) {
        self.requests += 1;
        self.input_tokens += usage.input_tokens;
        self.output_tokens += usage.output_tokens;
        self.cache_creation_input_tokens += usage.cache_creation_input_tokens;
        self.cache_read_input_tokens += usage.cache_read_input_tokens;
    }

    fn merge(&mut self, other: &UsageTotals) {
        self.requests += other.requests;
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LedgerFile {
    #[serde(default = "default_version")]
    version: u32,
    /// `YYYY-MM-DD` (local date) -> `provider/model` -> totals.
    #[serde(default)]
    days: BTreeMap<String, BTreeMap<String, UsageTotals>>,
}

struct LedgerState {
    file: LedgerFile,
    session: UsageTotals,
    session_by_model: BTreeMap<String, UsageTotals>,
}

impl LedgerState {
    fn load() -> Self {
        let file = ledger_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|contents| serde_json::from_str::<LedgerFile>(&contents).ok())
            .unwrap_or_default();
        Self {
            file,
            session: UsageTotals::default(),
            session_by_model: BTreeMap::new(),
        }
    }

    fn prune(&mut self, today: &str) {
        let cutoff = (Local::now() - ChronoDuration::days(RETENTION_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        self.file
            .days
            .retain(|day, _| day.as_str() >= cutoff.as_str());
        let _ = today;
    }

    fn save(&self) {
        let Some(path) = ledger_path() else {
            return;
        };
        if let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            log::warn!("failed to create usage ledger directory: {error}");
            return;
        }
        match serde_json::to_string_pretty(&self.file) {
            Ok(json) => {
                if let Err(error) = std::fs::write(&path, json) {
                    log::warn!("failed to write usage ledger: {error}");
                }
            }
            Err(error) => log::warn!("failed to serialize usage ledger: {error}"),
        }
    }
}

static STATE: LazyLock<Mutex<LedgerState>> = LazyLock::new(|| Mutex::new(LedgerState::load()));

fn ledger_path() -> Option<PathBuf> {
    Some(paths::data_dir().join("usage_ledger.json"))
}

fn model_key(provider: &str, model: &str) -> String {
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() {
        model.to_string()
    } else if model.is_empty() {
        provider.to_string()
    } else {
        format!("{provider}/{model}")
    }
}

#[derive(Clone, Debug, Default)]
pub struct UsageSnapshot {
    pub today: UsageTotals,
    pub last_7_days: UsageTotals,
    pub session: UsageTotals,
    /// Today's usage per `provider/model`, sorted by total tokens descending.
    pub today_by_model: Vec<(String, UsageTotals)>,
    /// This session's usage per `provider/model`, sorted by total tokens descending.
    pub session_by_model: Vec<(String, UsageTotals)>,
}

/// Records one completion's token usage into the local ledger.
pub struct UsageLedger;

impl UsageLedger {
    pub fn record(provider: &str, model: &str, usage: &TokenUsage) {
        if usage.total_tokens() == 0 {
            return;
        }
        let mut state = STATE.lock();
        let today = Local::now().format("%Y-%m-%d").to_string();
        let key = model_key(provider, model);
        state
            .file
            .days
            .entry(today.clone())
            .or_default()
            .entry(key.clone())
            .or_default()
            .add_usage(usage);
        state.session.add_usage(usage);
        state
            .session_by_model
            .entry(key)
            .or_default()
            .add_usage(usage);
        state.prune(&today);
        state.save();
    }

    pub fn snapshot() -> UsageSnapshot {
        let state = STATE.lock();
        let today = Local::now().format("%Y-%m-%d").to_string();
        let mut snapshot = UsageSnapshot {
            session: state.session.clone(),
            ..Default::default()
        };

        for (day, models) in &state.file.days {
            let mut day_totals = UsageTotals::default();
            for totals in models.values() {
                day_totals.merge(totals);
            }
            if day.as_str() == today.as_str() {
                snapshot.today = day_totals.clone();
                snapshot.today_by_model = sort_by_tokens(models);
            }
            let cutoff = (Local::now() - ChronoDuration::days(6))
                .format("%Y-%m-%d")
                .to_string();
            if day.as_str() >= cutoff.as_str() && day.as_str() <= today.as_str() {
                snapshot.last_7_days.merge(&day_totals);
            }
        }
        snapshot.session_by_model = sort_by_tokens(&state.session_by_model);
        snapshot
    }

    /// Clears all recorded usage (both on disk and for the current session).
    pub fn clear() {
        let mut state = STATE.lock();
        state.file.days.clear();
        state.session = UsageTotals::default();
        state.session_by_model.clear();
        state.save();
    }

    /// Path of the on-disk usage ledger, when the data directory is available.
    pub fn file_path() -> Option<PathBuf> {
        ledger_path()
    }
}

fn sort_by_tokens(models: &BTreeMap<String, UsageTotals>) -> Vec<(String, UsageTotals)> {
    let mut entries: Vec<(String, UsageTotals)> = models
        .iter()
        .map(|(key, totals)| (key.clone(), totals.clone()))
        .collect();
    entries.sort_by(|a, b| {
        b.1.total_tokens()
            .cmp(&a.1.total_tokens())
            .then_with(|| a.0.cmp(&b.0))
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_accumulate_usage() {
        let mut totals = UsageTotals::default();
        totals.add_usage(&TokenUsage {
            input_tokens: 100,
            output_tokens: 20,
            cache_creation_input_tokens: 5,
            cache_read_input_tokens: 40,
        });
        totals.add_usage(&TokenUsage {
            input_tokens: 50,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        });
        assert_eq!(totals.requests, 2);
        assert_eq!(totals.input_tokens, 150);
        assert_eq!(totals.output_tokens, 30);
        assert_eq!(totals.cache_creation_input_tokens, 5);
        assert_eq!(totals.cache_read_input_tokens, 40);
        assert_eq!(totals.total_tokens(), 225);
    }

    #[test]
    fn merges_totals_and_builds_model_keys() {
        let mut a = UsageTotals::default();
        a.add_usage(&TokenUsage {
            input_tokens: 10,
            output_tokens: 1,
            ..Default::default()
        });
        let mut b = UsageTotals::default();
        b.merge(&a);
        assert_eq!(b.requests, 1);
        assert_eq!(b.total_tokens(), 11);
        assert_eq!(model_key("openai", "gpt"), "openai/gpt");
        assert_eq!(model_key("", "gpt"), "gpt");
        assert_eq!(model_key("openai", " "), "openai");
    }
}
