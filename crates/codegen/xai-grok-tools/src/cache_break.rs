//! LOCAL(token-economy): prompt-cache break detection.
//!
//! Every main-turn sample feeds [`observe`], which compares it with the previous
//! request of the same session. A high hit rate that suddenly collapses is either an
//! explainable prefix change (model switch, history rewrite) or an unexplained cliff;
//! either way it is recorded so `/stats` and `unified.jsonl` can correlate it with a
//! compaction, a tool-set change, or a provider-side cache eviction.
//!
//! Records live in `grok_home/cache/cache-breaks.jsonl` and never affect a request.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

/// Previous request must have been well cached for a drop to be meaningful.
pub const MIN_PREV_HIT_RATE: f64 = 0.9;
/// Absolute cached-token collapse that counts even when the prompt grew.
pub const MIN_CACHED_DROP_TOKENS: u64 = 20_000;
/// Hit-rate collapse that counts even below the absolute threshold.
pub const MIN_HIT_RATE_DROP: f64 = 0.30;
/// A gap at or above this is treated as the provider's cache TTL expiring.
pub const IDLE_EXPIRY_MS: u64 = 5 * 60 * 1000;

const MAX_FILE_BYTES: u64 = 1 << 20;
const RETAIN_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const MAX_TRACKED_SESSIONS: usize = 512;

/// The cache-relevant numbers of one request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheTurn {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
}

impl CacheTurn {
    pub fn hit_rate(self) -> f64 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            self.cached_tokens as f64 / self.prompt_tokens as f64
        }
    }
}

/// What the comparison says about the cliff. Only [`Self::Unknown`] is a real surprise;
/// the other two name a prefix change the caller can confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheBreakReason {
    ModelSwitch,
    HistoryRewrite,
    /// First request of a new turn soon after the previous one; an expected prefix change.
    NewTurnCold,
    /// First request after a gap long enough for the provider cache to expire.
    IdleExpiry,
    /// Cached tokens did not drop; a fast-growing prompt diluted the hit rate.
    Dilution,
    Unknown,
}

impl CacheBreakReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModelSwitch => "model_switch",
            Self::HistoryRewrite => "history_rewrite",
            Self::NewTurnCold => "new_turn_cold",
            Self::IdleExpiry => "idle_expiry",
            Self::Dilution => "dilution",
            Self::Unknown => "unknown",
        }
    }
}

/// One recorded cliff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheBreakRecord {
    pub ts_unix_ms: u64,
    pub session_id: String,
    pub model_id: String,
    pub prompt_tokens: u64,
    /// Prompt size of the previous request in the same session; old rows are 0.
    #[serde(default)]
    pub previous_prompt_tokens: u64,
    /// This request's prompt growth over the previous one; old rows are 0.
    #[serde(default)]
    pub prompt_delta: i64,
    /// Time since the previous request; old rows are 0.
    #[serde(default)]
    pub gap_ms: u64,
    /// Turn that owns this request; old rows lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    pub cached_before: u64,
    pub cached_after: u64,
    /// Cached tokens lost relative to the previous request; old rows are 0.
    #[serde(default)]
    pub cached_drop_tokens: u64,
    pub hit_rate_before: f64,
    pub hit_rate_after: f64,
    pub reason: CacheBreakReason,
}

impl CacheBreakRecord {
    /// Tokens this request paid uncached; the first-order cost of the cliff.
    pub fn uncached_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_sub(self.cached_after)
    }
}

/// Pure comparison: `None` when the two requests are not a cliff.
/// `prev_model` is the model of the previous request, so a switch is classified before
/// the prompt-size heuristic.
pub fn evaluate(
    prev: CacheTurn,
    curr: CacheTurn,
    prev_model: &str,
    model: &str,
    same_turn: bool,
    gap_ms: u64,
) -> Option<CacheBreakReason> {
    if prev.prompt_tokens == 0
        || curr.prompt_tokens == 0
        || prev.hit_rate() < MIN_PREV_HIT_RATE
    {
        return None;
    }
    let cached_drop = prev.cached_tokens.saturating_sub(curr.cached_tokens);
    let rate_drop = prev.hit_rate() - curr.hit_rate();
    if cached_drop < MIN_CACHED_DROP_TOKENS && rate_drop < MIN_HIT_RATE_DROP {
        return None;
    }
    if prev_model != model {
        return Some(CacheBreakReason::ModelSwitch);
    }
    if curr.cached_tokens >= prev.cached_tokens {
        // No cached prefix was lost: the hit rate fell only because the prompt grew.
        return Some(CacheBreakReason::Dilution);
    }
    if curr.prompt_tokens < prev.prompt_tokens {
        return Some(CacheBreakReason::HistoryRewrite);
    }
    if !same_turn {
        return Some(if gap_ms >= IDLE_EXPIRY_MS {
            CacheBreakReason::IdleExpiry
        } else {
            CacheBreakReason::NewTurnCold
        });
    }
    Some(CacheBreakReason::Unknown)
}

struct LastTurn {
    turn: CacheTurn,
    model: String,
    ts_unix_ms: u64,
    turn_id: u64,
}

static LAST_TURN: LazyLock<Mutex<HashMap<String, LastTurn>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// Feed one main-turn request. Returns a record (already appended to disk) when the
/// request broke the session's cache. Process-local state; a restart starts cold, which
/// is correct because the first request of a resumed session is also cold.
pub fn observe(
    session_id: &str,
    model_id: &str,
    prompt_tokens: u64,
    cached_tokens: u64,
    turn_id: u64,
    now_unix_ms: u64,
) -> Option<CacheBreakRecord> {
    if prompt_tokens == 0 {
        // Degenerate sample (e.g. provider omitted usage): skip it without
        // replacing the session anchor so the next real request still compares
        // against the last valid one.
        return None;
    }
    let curr = CacheTurn {
        prompt_tokens,
        cached_tokens,
    };
    let prev = {
        let mut map = LAST_TURN.lock().ok()?;
        if map.len() > MAX_TRACKED_SESSIONS {
            map.clear();
        }
        map.insert(
            session_id.to_string(),
            LastTurn {
                turn: curr,
                model: model_id.to_string(),
                ts_unix_ms: now_unix_ms,
                turn_id,
            },
        )
        .map(|last| (last.turn, last.model, last.ts_unix_ms, last.turn_id))
    };
    let (prev_turn, prev_model, prev_ts, prev_turn_id) = prev?;
    let gap_ms = now_unix_ms.saturating_sub(prev_ts);
    let reason = evaluate(
        prev_turn,
        curr,
        &prev_model,
        model_id,
        prev_turn_id == turn_id,
        gap_ms,
    )?;
    let record = CacheBreakRecord {
        ts_unix_ms: now_unix_ms,
        session_id: session_id.to_string(),
        model_id: model_id.to_string(),
        prompt_tokens,
        previous_prompt_tokens: prev_turn.prompt_tokens,
        prompt_delta: prompt_tokens as i64 - prev_turn.prompt_tokens as i64,
        gap_ms,
        turn_id: Some(turn_id),
        cached_before: prev_turn.cached_tokens,
        cached_after: cached_tokens,
        cached_drop_tokens: prev_turn.cached_tokens.saturating_sub(cached_tokens),
        hit_rate_before: prev_turn.hit_rate(),
        hit_rate_after: curr.hit_rate(),
        reason,
    };
    append(&xai_grok_config::grok_home(), &record);
    Some(record)
}

fn cache_break_path(grok_home: &Path) -> PathBuf {
    grok_home.join("cache").join("cache-breaks.jsonl")
}

/// Append one record; IO failures are silent (observability must not affect a turn).
pub fn append(grok_home: &Path, record: &CacheBreakRecord) {
    let path = cache_break_path(grok_home);
    let _guard = FILE_LOCK.lock();
    let write = |p: &Path| -> std::io::Result<()> {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)?;
        writeln!(
            file,
            "{}",
            serde_json::to_string(record).unwrap_or_default()
        )
    };
    if write(&path).is_err() {
        return;
    }
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) <= MAX_FILE_BYTES {
        return;
    }
    let Ok(content) = std::fs::read_to_string(&path) else {
        return;
    };
    let cutoff = record.ts_unix_ms.saturating_sub(RETAIN_MS);
    let kept: Vec<String> = content
        .lines()
        .filter_map(|line| serde_json::from_str::<CacheBreakRecord>(line).ok())
        .filter(|r| r.prompt_tokens > 0 && r.ts_unix_ms >= cutoff)
        .filter_map(|r| serde_json::to_string(&r).ok())
        .collect();
    let mut tmp = path.clone();
    tmp.set_extension("jsonl.tmp");
    if let Ok(mut out) = std::fs::File::create(&tmp) {
        let ok = kept
            .iter()
            .try_for_each(|line| writeln!(out, "{line}"))
            .is_ok();
        drop(out);
        if ok {
            let _ = std::fs::rename(&tmp, &path);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Read recorded cliffs (bad lines skipped). Missing file or home returns empty.
pub fn load(grok_home: Option<&Path>) -> Vec<CacheBreakRecord> {
    let Some(home) = grok_home else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(cache_break_path(home)) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|r: &CacheBreakRecord| r.prompt_tokens > 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(prompt: u64, cached: u64) -> CacheTurn {
        CacheTurn {
            prompt_tokens: prompt,
            cached_tokens: cached,
        }
    }

    #[test]
    fn no_break_on_small_drop() {
        let prev = turn(100_000, 98_000);
        let curr = turn(100_000, 90_000);
        assert_eq!(evaluate(prev, curr, "m", "m", true, 1_000), None);
    }

    #[test]
    fn absolute_cached_drop_triggers() {
        let prev = turn(100_000, 98_000);
        let curr = turn(120_000, 70_000);
        assert_eq!(
            evaluate(prev, curr, "m", "m", true, 1_000),
            Some(CacheBreakReason::Unknown)
        );
    }

    #[test]
    fn new_turn_cold_is_distinguished_from_a_mid_turn_cliff() {
        let prev = turn(100_000, 98_000);
        let curr = turn(110_000, 70_000);
        assert_eq!(
            evaluate(prev, curr, "m", "m", false, 30_000),
            Some(CacheBreakReason::NewTurnCold)
        );
    }

    #[test]
    fn long_gap_is_idle_expiry() {
        let prev = turn(100_000, 98_000);
        let curr = turn(110_000, 0);
        assert_eq!(
            evaluate(prev, curr, "m", "m", false, IDLE_EXPIRY_MS),
            Some(CacheBreakReason::IdleExpiry)
        );
    }

    #[test]
    fn hit_rate_collapse_triggers_on_a_smaller_prompt() {
        let prev = turn(100_000, 95_000);
        let curr = turn(50_000, 40_000);
        assert_eq!(
            evaluate(prev, curr, "m", "m", true, 1_000),
            Some(CacheBreakReason::HistoryRewrite)
        );
    }

    #[test]
    fn low_previous_hit_rate_is_not_a_break() {
        let prev = turn(100_000, 50_000);
        let curr = turn(100_000, 0);
        assert_eq!(evaluate(prev, curr, "m", "m", true, 1_000), None);
    }

    #[test]
    fn model_switch_is_classified_before_history_rewrite() {
        let prev = turn(100_000, 95_000);
        let curr = turn(90_000, 0);
        assert_eq!(
            evaluate(prev, curr, "old-model", "new-model", true, 1_000),
            Some(CacheBreakReason::ModelSwitch)
        );
    }

    #[test]
    fn first_request_of_a_session_never_triggers() {
        let first = turn(0, 0);
        assert_eq!(
            evaluate(first, turn(50_000, 0), "m", "m", false, 1_000),
            None
        );
    }

    #[test]
    fn zero_prompt_sample_is_never_a_break_and_never_replaces_the_anchor() {
        let prev = turn(100_000, 98_000);
        assert_eq!(
            evaluate(prev, turn(0, 0), "m", "m", true, 1_000),
            None,
            "a degenerate zero-prompt sample must not be classified"
        );
        assert_eq!(observe("s-zero", "m", 0, 0, 1, 1_000), None);
    }

    #[test]
    fn cached_growth_with_prompt_dilution_is_not_a_real_cliff() {
        let prev = turn(34_000, 30_700); // 90.3% hit rate
        let curr = turn(82_900, 33_800); // 40.8% hit rate, cached grew
        assert_eq!(
            evaluate(prev, curr, "m", "m", true, 1_000),
            Some(CacheBreakReason::Dilution)
        );
    }

    #[test]
    fn record_serializes_camel_case_and_counts_uncached_tokens() {
        let record = CacheBreakRecord {
            ts_unix_ms: 1,
            session_id: "s".into(),
            model_id: "m".into(),
            prompt_tokens: 120_000,
            previous_prompt_tokens: 100_000,
            prompt_delta: 20_000,
            gap_ms: 1_500,
            turn_id: Some(3),
            cached_before: 98_000,
            cached_after: 10_000,
            cached_drop_tokens: 88_000,
            hit_rate_before: 0.98,
            hit_rate_after: 0.08,
            reason: CacheBreakReason::Unknown,
        };
        assert_eq!(record.uncached_tokens(), 110_000);
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains("\"sessionId\":\"s\""), "{json}");
        assert!(json.contains("\"cachedDropTokens\":88000\""), "{json}");
        assert!(json.contains("\"reason\":\"unknown\""), "{json}");
    }

    #[test]
    fn old_records_without_cached_drop_tokens_still_load() {
        let legacy = r#"{
            "tsUnixMs": 1,
            "sessionId": "s",
            "modelId": "m",
            "promptTokens": 120000,
            "previousPromptTokens": 100000,
            "promptDelta": 20000,
            "gapMs": 1500,
            "turnId": 3,
            "cachedBefore": 98000,
            "cachedAfter": 10000,
            "hitRateBefore": 0.98,
            "hitRateAfter": 0.08,
            "reason": "unknown"
        }"#;
        let record: CacheBreakRecord = serde_json::from_str(legacy).expect("legacy row parses");
        assert_eq!(record.cached_drop_tokens, 0);
        assert_eq!(record.reason, CacheBreakReason::Unknown);
    }

    #[test]
    fn load_skips_legacy_zero_prompt_rows() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let home = std::env::temp_dir().join(format!(
            "cache-break-load-{}-{unique}",
            std::process::id()
        ));
        let path = cache_break_path(&home);
        std::fs::create_dir_all(path.parent().expect("cache dir")).expect("mkdir");
        let zero_prompt = r#"{"tsUnixMs":1,"sessionId":"s","modelId":"m","promptTokens":0,"cachedBefore":100000,"cachedAfter":0,"hitRateBefore":0.9,"hitRateAfter":0.0,"reason":"history_rewrite"}"#;
        let normal = r#"{"tsUnixMs":2,"sessionId":"s","modelId":"m","promptTokens":100000,"previousPromptTokens":100000,"promptDelta":0,"gapMs":1000,"cachedBefore":95000,"cachedAfter":70000,"hitRateBefore":0.95,"hitRateAfter":0.7,"reason":"unknown"}"#;
        std::fs::write(&path, format!("{zero_prompt}\n{normal}\n")).expect("write");
        let rows = load(Some(&home));
        assert_eq!(rows.len(), 1, "zero-prompt row must be skipped");
        assert_eq!(rows[0].prompt_tokens, 100_000);
        assert_eq!(rows[0].cached_drop_tokens, 0);
        let _ = std::fs::remove_dir_all(&home);
    }
}
