//! LOCAL: per-run Code Mode usage ledger for `/stats` and adoption/benefit A/B.
//!
//! Every completed `codemode` run appends one JSONL row under
//! `grok_home/cache/codemode-usage.jsonl` with nested-call counts, duration,
//! result sizes, error kind, and the per-tool call distribution. IO failures are
//! silent so the ledger never affects the inference/tool path.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const RETAIN_MS: u64 = 35 * 24 * 60 * 60 * 1000;

static FILE_LOCK: Mutex<()> = Mutex::new(());

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One completed `codemode` tool run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeRunRecord {
    /// Unix 毫秒时间戳；写入时由 [`record`] 补齐。
    #[serde(default)]
    pub ts_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// `run` / `wait` / `terminate`.
    #[serde(default)]
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell: Option<String>,
    /// Nested tool calls dispatched by the script (including failed ones).
    #[serde(default)]
    pub nested_calls: u32,
    /// Nested calls whose trace status was error or cancelled.
    #[serde(default)]
    pub failed_nested_calls: u32,
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub code_bytes: usize,
    #[serde(default)]
    pub output_bytes: usize,
    #[serde(default)]
    pub value_bytes: usize,
    #[serde(default)]
    pub rendered_bytes: usize,
    #[serde(default)]
    pub catalog_tools: usize,
    #[serde(default)]
    pub images: usize,
    #[serde(default)]
    pub warnings: usize,
    #[serde(default)]
    pub logs_truncated: bool,
    #[serde(default)]
    pub code_truncated: bool,
    #[serde(default)]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Wire-name -> call count within this run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u32>,
}

/// Window aggregate over [`CodemodeRunRecord`] rows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CodemodeUsageAggregate {
    pub runs: u64,
    pub ok_runs: u64,
    pub failed_runs: u64,
    pub nested_calls: u64,
    pub failed_nested_calls: u64,
    pub avg_duration_ms: u64,
    pub avg_nested_per_run: f64,
    pub top_tools: Vec<(String, u64)>,
}

impl CodemodeUsageAggregate {
    pub fn is_empty(&self) -> bool {
        self.runs == 0
    }
}

fn ledger_path(grok_home: &Path) -> PathBuf {
    grok_home.join("cache").join("codemode-usage.jsonl")
}

/// Append one run; stamps `ts_unix_ms` when unset and prunes by retain window
/// when the file exceeds the size cap.
pub fn record(grok_home: &Path, mut sampled: CodemodeRunRecord) {
    if sampled.ts_unix_ms == 0 {
        sampled.ts_unix_ms = now_unix_ms();
    }
    let path = ledger_path(grok_home);
    let _guard = FILE_LOCK.lock();
    let append = |s: &CodemodeRunRecord, p: &Path| -> std::io::Result<()> {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)?;
        writeln!(file, "{}", serde_json::to_string(s).unwrap_or_default())
    };
    if append(&sampled, &path).is_err() {
        return;
    }
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) <= MAX_FILE_BYTES {
        return;
    }
    let Ok(content) = std::fs::read_to_string(&path) else {
        return;
    };
    let cutoff = sampled.ts_unix_ms.saturating_sub(RETAIN_MS);
    let kept: Vec<String> = content
        .lines()
        .filter_map(|line| serde_json::from_str::<CodemodeRunRecord>(line).ok())
        .filter(|r| r.ts_unix_ms >= cutoff)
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

/// Read all records (bad lines skipped). Missing file or `None` home returns empty.
pub fn load(grok_home: Option<&Path>) -> Vec<CodemodeRunRecord> {
    let Some(home) = grok_home else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(ledger_path(home)) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Aggregate rows whose timestamp is at or after `since_ms`.
pub fn aggregate_since(records: &[CodemodeRunRecord], since_ms: u64) -> CodemodeUsageAggregate {
    let window: Vec<&CodemodeRunRecord> = records
        .iter()
        .filter(|r| r.ts_unix_ms >= since_ms)
        .collect();
    let runs = window.len() as u64;
    if runs == 0 {
        return CodemodeUsageAggregate::default();
    }
    let ok_runs = window.iter().filter(|r| r.ok).count() as u64;
    let nested_calls: u64 = window.iter().map(|r| u64::from(r.nested_calls)).sum();
    let failed_nested_calls: u64 = window
        .iter()
        .map(|r| u64::from(r.failed_nested_calls))
        .sum();
    let duration_sum: u64 = window.iter().map(|r| r.duration_ms).sum();
    let mut tools: BTreeMap<String, u64> = BTreeMap::new();
    for record in &window {
        for (name, count) in &record.tools {
            *tools.entry(name.clone()).or_default() += u64::from(*count);
        }
    }
    let mut top_tools: Vec<(String, u64)> = tools.into_iter().collect();
    top_tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_tools.truncate(5);
    CodemodeUsageAggregate {
        runs,
        ok_runs,
        failed_runs: runs.saturating_sub(ok_runs),
        nested_calls,
        failed_nested_calls,
        avg_duration_ms: duration_sum / runs,
        avg_nested_per_run: nested_calls as f64 / runs as f64,
        top_tools,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_load_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut record_row = CodemodeRunRecord {
            session_id: Some("s1".to_string()),
            action: "run".to_string(),
            nested_calls: 3,
            ok: true,
            duration_ms: 120,
            ..Default::default()
        };
        record_row.tools.insert("read_file".to_string(), 2);
        record(dir.path(), record_row);
        let rows = load(Some(dir.path()));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id.as_deref(), Some("s1"));
        assert!(rows[0].ts_unix_ms > 0);
        assert_eq!(rows[0].tools.get("read_file"), Some(&2));
    }

    #[test]
    fn aggregate_sums_counts_and_sorts_tools() {
        let rows = vec![
            CodemodeRunRecord {
                ts_unix_ms: 2_000,
                nested_calls: 4,
                failed_nested_calls: 1,
                ok: true,
                duration_ms: 100,
                tools: BTreeMap::from([("read_file".to_string(), 3), ("grep".to_string(), 1)]),
                ..Default::default()
            },
            CodemodeRunRecord {
                ts_unix_ms: 3_000,
                nested_calls: 2,
                failed_nested_calls: 0,
                ok: false,
                duration_ms: 200,
                tools: BTreeMap::from([("grep".to_string(), 2)]),
                ..Default::default()
            },
            CodemodeRunRecord {
                ts_unix_ms: 10,
                nested_calls: 9,
                ok: true,
                ..Default::default()
            },
        ];
        let agg = aggregate_since(&rows, 1_000);
        assert_eq!(agg.runs, 2);
        assert_eq!(agg.ok_runs, 1);
        assert_eq!(agg.failed_runs, 1);
        assert_eq!(agg.nested_calls, 6);
        assert_eq!(agg.failed_nested_calls, 1);
        assert_eq!(agg.avg_duration_ms, 150);
        assert!((agg.avg_nested_per_run - 3.0).abs() < 1e-9);
        assert_eq!(agg.top_tools[0], ("grep".to_string(), 3));
        assert_eq!(agg.top_tools[1], ("read_file".to_string(), 3));
    }

    #[test]
    fn aggregate_empty_window_is_empty() {
        let agg = aggregate_since(&[], 1_000);
        assert!(agg.is_empty());
        assert_eq!(agg.avg_nested_per_run, 0.0);
    }
}
