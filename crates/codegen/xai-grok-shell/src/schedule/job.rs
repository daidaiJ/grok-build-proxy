//! Signed job files: schema, validation, canonical JSON, HMAC signing,
//! owner identity, key management, preflight, audit and last-tick files.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use hmac::Mac;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::cron::{
    next_after_with_active, parse_rfc3339_ms, validate_active_hours_schema,
    validate_schedule_for_create, validate_schedule_schema,
};
use super::{
    ensure_dirs, SchedulePaths, AUDIT_MAX_BYTES, DEFAULT_GRACE_SECONDS, DEFAULT_MAX_ATTEMPTS,
    DEFAULT_ONCE_MAX_LATENESS_SECONDS, DEFAULT_RECURRING_MAX_LATENESS_SECONDS,
    DEFAULT_TIMEOUT_SECONDS, MAX_PROMPT_BYTES,
};

type HmacSha256 = hmac::Hmac<Sha256>;

const ULID_ALPHABET: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn default_grace_seconds() -> u64 {
    DEFAULT_GRACE_SECONDS
}

fn default_recurring_max_lateness_seconds() -> u64 {
    DEFAULT_RECURRING_MAX_LATENESS_SECONDS
}

pub fn default_timeout_seconds() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
}

pub fn default_max_attempts() -> u32 {
    DEFAULT_MAX_ATTEMPTS
}

pub fn default_permission_profile() -> String {
    "workspace-write".to_string()
}

fn default_keep_sessions() -> Option<u32> {
    Some(3)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MisfirePolicy {
    Latest,
    Skip,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Misfire {
    pub policy: MisfirePolicy,
    #[serde(default = "default_grace_seconds")]
    pub grace_seconds: u64,
    #[serde(default = "default_recurring_max_lateness_seconds")]
    pub max_lateness_seconds: u64,
}

impl Default for Misfire {
    fn default() -> Self {
        Self {
            policy: MisfirePolicy::Latest,
            grace_seconds: DEFAULT_GRACE_SECONDS,
            max_lateness_seconds: DEFAULT_RECURRING_MAX_LATENESS_SECONDS,
        }
    }
}

impl Misfire {
    pub fn once_default() -> Self {
        Self {
            policy: MisfirePolicy::Latest,
            grace_seconds: DEFAULT_GRACE_SECONDS,
            max_lateness_seconds: DEFAULT_ONCE_MAX_LATENESS_SECONDS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveHours {
    pub start: String,
    pub end: String,
    pub timezone: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleSpec {
    Once { at: String },
    Interval { every_seconds: i64, anchor_at: String },
    Calendar { cron: String, timezone: String },
}

impl ScheduleSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            ScheduleSpec::Once { .. } => "once",
            ScheduleSpec::Interval { .. } => "interval",
            ScheduleSpec::Calendar { .. } => "calendar",
        }
    }

    pub fn is_once(&self) -> bool {
        matches!(self, ScheduleSpec::Once { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum Delivery {
    Existing { session_id: String },
    NewOnce,
    NewEach {
        #[serde(default = "default_keep_sessions")]
        keep_sessions: Option<u32>,
    },
}

impl Delivery {
    pub fn target_kind(&self) -> &'static str {
        match self {
            Delivery::Existing { .. } => "existing",
            Delivery::NewOnce => "new_once",
            Delivery::NewEach { .. } => "new_each",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Execution {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_sha256: Option<String>,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default = "default_permission_profile")]
    pub permission_profile: String,
    #[serde(default)]
    pub allow_rules: Vec<String>,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Job {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub schedule: ScheduleSpec,
    #[serde(default)]
    pub misfire: Misfire,
    #[serde(default)]
    pub active_hours: Option<ActiveHours>,
    pub delivery: Delivery,
    pub execution: Execution,
    pub created_at: String,
    pub created_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LastTick {
    pub at_ms: i64,
    pub version: String,
    pub duration_ms: u64,
    pub due_count: usize,
    pub claimed_count: usize,
}

#[derive(Debug, Clone)]
pub struct PreflightReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl PreflightReport {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// One job file on disk, with either the verified job or the verification error.
#[derive(Debug, Clone)]
pub struct JobEntry {
    pub id: String,
    pub path: PathBuf,
    pub job: std::result::Result<Job, String>,
}

// ---------------------------------------------------------------------------
// Owner / keys / hashing
// ---------------------------------------------------------------------------

#[cfg(unix)]
pub fn current_owner_id() -> String {
    // SAFETY: getuid(2) has no preconditions.
    unsafe { libc::getuid() }.to_string()
}

#[cfg(windows)]
pub fn current_owner_id() -> String {
    match windows_sid_string() {
        Ok(sid) => sid,
        Err(_) => std::env::var("USERNAME").unwrap_or_else(|_| "unknown".to_string()),
    }
}

#[cfg(not(any(unix, windows)))]
pub fn current_owner_id() -> String {
    "unknown".to_string()
}

#[cfg(windows)]
fn windows_sid_string() -> Result<String> {
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PWSTR;

    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| anyhow!("OpenProcessToken: {e}"))?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(token);
            bail!("GetTokenInformation returned length 0");
        }
        let mut buf = vec![0u8; len as usize];
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        );
        if let Err(e) = result {
            let _ = CloseHandle(token);
            bail!("GetTokenInformation: {e}");
        }
        let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = token_user.User.Sid;
        let mut out = PWSTR::null();
        let convert = ConvertSidToStringSidW(sid, &mut out);
        let _ = CloseHandle(token);
        convert.map_err(|e| anyhow!("ConvertSidToStringSidW: {e}"))?;
        let text = out
            .to_string()
            .map_err(|e| anyhow!("SID string decode: {e}"))?;
        let _ = LocalFree(Some(HLOCAL(out.0 as *mut _)));
        Ok(text)
    }
}

fn generate_key_bytes() -> Vec<u8> {
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(Uuid::new_v4().as_bytes());
    key.extend_from_slice(Uuid::new_v4().as_bytes());
    key
}

/// 128-bit random claim token as 32 lowercase hex characters.
pub fn generate_token() -> String {
    let uuid = Uuid::new_v4();
    let mut hex = String::with_capacity(32);
    for byte in uuid.as_bytes().iter() {
        let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
    }
    hex
}

/// Load the master key, creating a fresh owner-only key when absent.
pub fn load_or_create_key(paths: &SchedulePaths) -> Result<Vec<u8>> {
    ensure_dirs(paths)?;
    let path = paths.master_key_path();
    if path.exists() {
        ensure_owner_only_file(&path)?;
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        if bytes.len() != 32 {
            bail!(
                "master key {} must be 32 bytes (found {})",
                path.display(),
                bytes.len()
            );
        }
        return Ok(bytes);
    }
    let key = generate_key_bytes();
    crate::util::secure_file::write_secure_file(&path, &key)?;
    Ok(key)
}

/// Load the existing master key without creating one.
pub fn load_key(paths: &SchedulePaths) -> Result<Vec<u8>> {
    let path = paths.master_key_path();
    ensure_owner_only_file(&path)?;
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    if bytes.len() != 32 {
        bail!(
            "master key {} must be 32 bytes (found {})",
            path.display(),
            bytes.len()
        );
    }
    Ok(bytes)
}

fn ensure_owner_only_file(path: &Path) -> Result<()> {
    crate::util::secure_file::ensure_owner_only_permissions(path)
        .with_context(|| format!("secure permissions on {}", path.display()))?;
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

pub fn prompt_sha256(prompt: &str) -> String {
    sha256_hex(prompt.as_bytes())
}

// ---------------------------------------------------------------------------
// IDs / canonical JSON / signatures
// ---------------------------------------------------------------------------

pub fn new_job_id() -> String {
    let ms = Utc::now().timestamp_millis().max(0) as u128;
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut random_bytes = Vec::with_capacity(32);
    random_bytes.extend_from_slice(first.as_bytes());
    random_bytes.extend_from_slice(second.as_bytes());
    let mut random80: u128 = 0;
    for byte in random_bytes.iter().take(10) {
        random80 = (random80 << 8) | u128::from(*byte);
    }
    let value: u128 = ((ms & ((1u128 << 48) - 1)) << 80) | random80;
    let alphabet: Vec<char> = ULID_ALPHABET.chars().collect();
    let mut chars = Vec::with_capacity(26);
    let mut v = value;
    for _ in 0..26 {
        let idx = (v & 31) as usize;
        chars.push(alphabet.get(idx).copied().unwrap_or('0'));
        v >>= 5;
    }
    chars.reverse();
    chars.into_iter().collect()
}

pub fn is_job_id_shape(id: &str) -> bool {
    id.len() == 26 && id.chars().all(|c| ULID_ALPHABET.contains(c))
}

fn canonical_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_value).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut parts = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(val) = map.get(key) {
                    let key_json = serde_json::to_string(key).unwrap_or_default();
                    parts.push(format!("{key_json}:{}", canonical_value(val)));
                }
            }
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Canonical JSON of the job with `signature` removed, keys sorted.
pub fn canonical_json(job: &Job) -> Result<String> {
    let mut unsigned = job.clone();
    unsigned.signature = None;
    let value = serde_json::to_value(&unsigned)?;
    Ok(canonical_value(&value))
}

pub fn sign_job(job: &mut Job, key: &[u8]) -> Result<()> {
    let canonical = canonical_json(job)?;
    let mut mac =
        HmacSha256::new_from_slice(key).map_err(|_| anyhow!("invalid HMAC key length"))?;
    mac.update(canonical.as_bytes());
    let bytes = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes.iter() {
        let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
    }
    job.signature = Some(format!("hmac-sha256:{hex}"));
    Ok(())
}

pub fn verify_job_signature(job: &Job, key: &[u8]) -> Result<()> {
    let signature = job
        .signature
        .as_deref()
        .ok_or_else(|| anyhow!("job has no signature"))?;
    let hex = signature
        .strip_prefix("hmac-sha256:")
        .ok_or_else(|| anyhow!("unsupported signature scheme"))?;
    let raw = decode_hex(hex).ok_or_else(|| anyhow!("signature is not valid hex"))?;
    if raw.len() != 32 {
        bail!("signature must be 32 bytes");
    }
    let canonical = canonical_json(job)?;
    let mut mac =
        HmacSha256::new_from_slice(key).map_err(|_| anyhow!("invalid HMAC key length"))?;
    mac.update(canonical.as_bytes());
    mac.verify_slice(&raw)
        .map_err(|_| anyhow!("signature verification failed"))?;
    Ok(())
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let hi = (bytes.get(i).copied()? as char).to_digit(16)?;
        let lo = (bytes.get(i + 1).copied()? as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_skill_name(name: &str) -> Result<()> {
    if name.is_empty() || name.chars().count() > 80 {
        bail!("skill name must be 1-80 characters");
    }
    if name == "." || name == ".." {
        bail!("invalid skill name");
    }
    if name
        .chars()
        .any(|c| c == '/' || c == '\\' || c == '\0' || c.is_control())
    {
        bail!("skill name must not contain path separators or control characters");
    }
    Ok(())
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| (b as char).is_ascii_hexdigit())
}

#[cfg(unix)]
fn is_system_dir(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    let text = path.to_string_lossy();
    let forbidden = [
        "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/dev", "/proc", "/sys", "/boot",
        "/root",
    ];
    forbidden.iter().any(|prefix| {
        text == *prefix || text.starts_with(&format!("{prefix}/"))
    })
}

#[cfg(windows)]
fn is_system_dir(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    let text = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    if text.ends_with(":\\") {
        return true;
    }
    let forbidden = [
        "c:\\windows",
        "c:\\program files",
        "c:\\program files (x86)",
        "c:\\programdata",
    ];
    forbidden.iter().any(|prefix| {
        text == *prefix || text.starts_with(&format!("{prefix}\\"))
    })
}

#[cfg(not(any(unix, windows)))]
fn is_system_dir(_path: &Path) -> bool {
    false
}

fn validate_local_cwd(cwd: &str) -> Result<()> {
    let raw = cwd.trim();
    if raw.is_empty() {
        bail!("execution.cwd must not be empty");
    }
    if raw.contains('\0') {
        bail!("execution.cwd must not contain a NUL character");
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with("//") {
        bail!("execution.cwd must be a local path (UNC/network paths are not allowed)");
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        bail!("execution.cwd must be an absolute path");
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        bail!("execution.cwd must not contain '..'");
    }
    let canonical = dunce::canonicalize(path)
        .with_context(|| format!("execution.cwd does not exist: {raw}"))?;
    if !canonical.is_dir() {
        bail!("execution.cwd is not a directory: {raw}");
    }
    if is_system_dir(&canonical) {
        bail!(
            "execution.cwd must not point at a system directory: {}",
            canonical.display()
        );
    }
    Ok(())
}

fn validate_misfire_schema(misfire: &Misfire) -> Result<()> {
    // Enum values are validated by serde; numeric bounds here.
    if misfire.grace_seconds > 7 * 86_400 {
        bail!("misfire.grace_seconds is too large");
    }
    if misfire.max_lateness_seconds > 365 * 86_400 {
        bail!("misfire.max_lateness_seconds is too large");
    }
    Ok(())
}

fn validate_delivery_schema(delivery: &Delivery) -> Result<()> {
    match delivery {
        Delivery::Existing { session_id } => {
            if session_id.trim().is_empty() {
                bail!("delivery.session_id must not be empty");
            }
            if session_id.len() > 256
                || session_id
                    .chars()
                    .any(|c| c == '/' || c == '\\' || c == '\0' || c.is_control())
            {
                bail!("delivery.session_id contains unsupported characters");
            }
        }
        Delivery::NewOnce => {}
        Delivery::NewEach { keep_sessions } => {
            if let Some(keep) = keep_sessions {
                if *keep == 0 || *keep > 100 {
                    bail!("delivery.keep_sessions must be between 1 and 100 (or null)");
                }
            }
        }
    }
    Ok(())
}

fn validate_execution_schema(exec: &Execution, is_once: bool) -> Result<()> {
    if exec.kind != "agent" {
        bail!("execution.kind must be \"agent\" (got \"{}\")", exec.kind);
    }
    if exec.prompt.is_empty() {
        bail!("execution.prompt must not be empty");
    }
    if exec.prompt.trim().is_empty() {
        bail!("execution.prompt must not be only whitespace");
    }
    if exec.prompt.len() > MAX_PROMPT_BYTES {
        bail!(
            "execution.prompt is {} bytes; the limit is {} bytes",
            exec.prompt.len(),
            MAX_PROMPT_BYTES
        );
    }
    if let Some(gate) = &exec.gate {
        if is_once {
            bail!("one-shot jobs cannot have a gate");
        }
        if let Some(err) =
            xai_grok_tools::implementations::grok_build::scheduler::gate::gate_command_error(gate)
        {
            bail!("execution.gate {err}");
        }
    }
    match (&exec.skill, &exec.skill_sha256) {
        (Some(skill), Some(sha)) => {
            validate_skill_name(skill)?;
            if !is_valid_sha256_hex(sha) {
                bail!("execution.skill_sha256 must be a 64-character hex sha256");
            }
        }
        (Some(_), None) => bail!("execution.skill_sha256 is required when execution.skill is set"),
        (None, Some(_)) => bail!("execution.skill_sha256 requires execution.skill"),
        (None, None) => {}
    }
    validate_local_cwd(&exec.cwd)?;
    if let Some(model) = &exec.model {
        if model.trim().is_empty() {
            bail!("execution.model must not be empty when set");
        }
    }
    if exec.permission_profile != "workspace-write" && exec.permission_profile != "read-only" {
        bail!(
            "execution.permission_profile \"{}\" is not supported (use workspace-write or read-only; yolo/bypass is forbidden)",
            exec.permission_profile
        );
    }
    if exec.allow_rules.len() > 64 {
        bail!("execution.allow_rules has too many entries (max 64)");
    }
    for rule in &exec.allow_rules {
        if rule.trim().is_empty() {
            bail!("execution.allow_rules contains an empty rule");
        }
        use xai_grok_workspace::permission::rules::parse_permission_rule;
        use xai_grok_workspace::permission::types::RuleAction;
        parse_permission_rule(rule, RuleAction::Allow)
            .map_err(|e| anyhow!("execution.allow_rules entry '{rule}' is invalid: {e}"))?;
    }
    if exec.timeout_seconds < 60 || exec.timeout_seconds > 7200 {
        bail!(
            "execution.timeout_seconds must be between 60 and 7200 (got {})",
            exec.timeout_seconds
        );
    }
    if exec.max_attempts < 1 || exec.max_attempts > 5 {
        bail!(
            "execution.max_attempts must be between 1 and 5 (got {})",
            exec.max_attempts
        );
    }
    Ok(())
}

pub fn validate_job_schema(job: &Job) -> Result<()> {
    if job.version != 1 {
        bail!("unsupported job version {} (expected 1)", job.version);
    }
    if !is_job_id_shape(&job.id) {
        bail!("job id must be a 26-character Crockford base32 ULID");
    }
    let name_len = job.name.chars().count();
    if name_len == 0 || name_len > 80 {
        bail!("job name must be 1-80 characters");
    }
    validate_schedule_schema(&job.schedule)?;
    validate_misfire_schema(&job.misfire)?;
    if let Some(active_hours) = &job.active_hours {
        validate_active_hours_schema(active_hours)?;
    }
    validate_delivery_schema(&job.delivery)?;
    validate_execution_schema(&job.execution, job.schedule.is_once())?;
    DateTime::parse_from_rfc3339(&job.created_at)
        .map_err(|e| anyhow!("invalid created_at: {e}"))?;
    if job.created_by.trim().is_empty() {
        bail!("created_by must not be empty");
    }
    Ok(())
}

pub fn validate_job_for_create(job: &Job, now: i64) -> Result<()> {
    validate_job_schema(job)?;
    validate_schedule_for_create(&job.schedule, job.active_hours.as_ref(), now)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Job file I/O / listing / skills / audit / preflight / rekey
// ---------------------------------------------------------------------------

pub fn load_job(paths: &SchedulePaths, key: &[u8], id: &str) -> Result<Job> {
    if !is_job_id_shape(id) {
        bail!("invalid job id '{id}'");
    }
    let path = paths.job_path(id);
    let data = fs::read(&path).with_context(|| format!("read job {}", path.display()))?;
    let job: Job = serde_json::from_slice(&data)
        .with_context(|| format!("parse job {}", path.display()))?;
    if job.id != id {
        bail!("job id mismatch: file says '{}', requested '{id}'", job.id);
    }
    validate_job_schema(&job)?;
    let owner = current_owner_id();
    if job.created_by != owner {
        bail!(
            "job owner '{}' does not match current user '{owner}'",
            job.created_by
        );
    }
    verify_job_signature(&job, key)?;
    Ok(job)
}

pub fn load_job_with_key(paths: &SchedulePaths, id: &str) -> Result<Job> {
    let key = load_or_create_key(paths)?;
    load_job(paths, &key, id)
}

pub fn write_job_file(paths: &SchedulePaths, job: &Job) -> Result<()> {
    ensure_dirs(paths)?;
    let path = paths.job_path(&job.id);
    let tmp = paths.jobs_dir().join(format!("{}.json.tmp", job.id));
    let mut bytes = serde_json::to_vec_pretty(job)?;
    bytes.push(b'\n');
    crate::util::secure_file::write_secure_file(&tmp, &bytes)?;
    if let Ok(file) = fs::OpenOptions::new().write(true).open(&tmp) {
        let _ = file.sync_all();
    }
    fs::rename(&tmp, &path).with_context(|| {
        let _ = fs::remove_file(&tmp);
        format!("replace job file {}", path.display())
    })?;
    Ok(())
}

pub fn count_job_files(paths: &SchedulePaths) -> Result<usize> {
    let dir = paths.jobs_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json")
            && path.is_file()
        {
            count += 1;
        }
    }
    Ok(count)
}

fn list_job_ids(paths: &SchedulePaths) -> Result<Vec<String>> {
    let dir = paths.jobs_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if !path.is_file() {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            ids.push(stem.to_string());
        }
    }
    ids.sort();
    Ok(ids)
}

pub fn list_job_entries(paths: &SchedulePaths, key: &[u8]) -> Result<Vec<JobEntry>> {
    let ids = list_job_ids(paths)?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let path = paths.job_path(&id);
        let job = load_job(paths, key, &id).map_err(|e| format!("{e:#}"));
        out.push(JobEntry { id, path, job });
    }
    Ok(out)
}

pub fn resolve_skill_file(paths: &SchedulePaths, cwd: &Path, name: &str) -> Result<PathBuf> {
    validate_skill_name(name)?;
    let candidates = [
        cwd.join(".grok").join("skills").join(name).join("SKILL.md"),
        cwd.join(".claude").join("skills").join(name).join("SKILL.md"),
        paths.home().join("skills").join(name).join("SKILL.md"),
        paths
            .home()
            .join("bundled")
            .join("skills")
            .join(name)
            .join("SKILL.md"),
    ];
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    bail!(
        "skill '{name}' not found (looked in project .grok/.claude skills, ~/.grok/skills and bundled skills)"
    )
}

pub fn resolve_skill_sha256(paths: &SchedulePaths, cwd: &Path, name: &str) -> Result<String> {
    let file = resolve_skill_file(paths, cwd, name)?;
    let bytes = fs::read(&file).with_context(|| format!("read skill {}", file.display()))?;
    Ok(sha256_hex(&bytes))
}

pub fn append_audit(
    paths: &SchedulePaths,
    event: &str,
    fields: Value,
) -> Result<()> {
    let logs = paths.logs_dir();
    xai_grok_config::create_dir_all_owner_only(&logs)?;
    let path = paths.audit_path();
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > AUDIT_MAX_BYTES {
            let rotated = path.with_extension("jsonl.1");
            let _ = fs::remove_file(&rotated);
            let _ = fs::rename(&path, &rotated);
        }
    }
    let mut obj = serde_json::Map::new();
    obj.insert("ts".into(), Value::String(now_rfc3339()));
    obj.insert("event".into(), Value::String(event.to_string()));
    if let Value::Object(map) = fields {
        for (key, val) in map {
            obj.insert(key, val);
        }
    }
    let mut line = serde_json::to_string(&Value::Object(obj))?;
    line.push('\n');
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path).with_context(|| format!("open {}", path.display()))?;
    let _ = crate::util::secure_file::ensure_owner_only_permissions(&path);
    file.write_all(line.as_bytes())?;
    Ok(())
}

pub fn write_last_tick(paths: &SchedulePaths, tick: &LastTick) -> Result<()> {
    ensure_dirs(paths)?;
    let path = paths.last_tick_path();
    let tmp = paths.schedules_dir().join("last_tick.json.tmp");
    let bytes = serde_json::to_vec_pretty(tick)?;
    crate::util::secure_file::write_secure_file(&tmp, &bytes)?;
    fs::rename(&tmp, &path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

pub fn read_last_tick(paths: &SchedulePaths) -> Result<Option<LastTick>> {
    let path = paths.last_tick_path();
    match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<LastTick>(&bytes) {
            Ok(tick) => Ok(Some(tick)),
            Err(e) => Err(anyhow!("parse {}: {e}", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

pub fn preflight_job(
    paths: &SchedulePaths,
    job: &Job,
    exe: &Path,
    now: i64,
) -> PreflightReport {
    let mut errors = Vec::new();
    let warnings = Vec::new();

    if !exe.is_file() {
        errors.push(format!("runner binary not found: {}", exe.display()));
    }

    let cwd = PathBuf::from(&job.execution.cwd);
    match dunce::canonicalize(&cwd) {
        Ok(canon) if canon.is_dir() => {
            let key = xai_grok_workspace::trust::workspace_key(&canon);
            if !xai_grok_workspace::folder_trust::is_trusted_this_process(&key) {
                errors.push(format!(
                    "cwd is not trusted: {} (open it in grok and accept trust first)",
                    canon.display()
                ));
            }
        }
        Ok(_) => errors.push(format!("cwd is not a directory: {}", cwd.display())),
        Err(e) => errors.push(format!("cwd is not accessible: {} ({e})", cwd.display())),
    }

    match next_after_with_active(&job.schedule, job.active_hours.as_ref(), now) {
        Ok(Some(_)) => {}
        Ok(None) => errors.push("schedule has no future occurrence".to_string()),
        Err(e) => errors.push(format!("schedule error: {e}")),
    }

    match &job.delivery {
        Delivery::Existing { session_id } => {
            if !super::engine::session_exists(paths, session_id)
                && !super::engine::session_is_active(paths, session_id)
            {
                errors.push(format!("delivery session not found: {session_id}"));
            }
        }
        Delivery::NewOnce | Delivery::NewEach { .. } => {}
    }

    if let Some(skill) = &job.execution.skill {
        let cwd_path = PathBuf::from(&job.execution.cwd);
        match resolve_skill_sha256(paths, &cwd_path, skill) {
            Ok(sha) => {
                let expected = job.execution.skill_sha256.as_deref().unwrap_or("");
                if !sha.eq_ignore_ascii_case(expected) {
                    errors.push(format!(
                        "skill '{skill}' content changed (sha256 {sha}); run schedule edit --skill {skill} to refresh"
                    ));
                }
            }
            Err(e) => errors.push(format!("{e:#}")),
        }
    }

    if let Some(gate) = &job.execution.gate {
        if let Some(err) =
            xai_grok_tools::implementations::grok_build::scheduler::gate::gate_command_error(gate)
        {
            errors.push(format!("execution.gate {err}"));
        }
    }

    // Verify the allow rules parse (schema validation does this too; kept explicit
    // here so preflight output names the failing rule).
    for rule in &job.execution.allow_rules {
        use xai_grok_workspace::permission::rules::parse_permission_rule;
        use xai_grok_workspace::permission::types::RuleAction;
        if let Err(e) = parse_permission_rule(rule, RuleAction::Allow) {
            errors.push(format!("allow rule '{rule}' is invalid: {e}"));
        }
    }

    PreflightReport { errors, warnings }
}

/// Re-sign every job with a fresh master key; archives the previous key once.
pub fn rekey_all(paths: &SchedulePaths) -> Result<usize> {
    let old_key = load_key(paths)?;
    let ids = list_job_ids(paths)?;
    let mut jobs = Vec::with_capacity(ids.len());
    for id in &ids {
        let path = paths.job_path(id);
        let data = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let job: Job =
            serde_json::from_slice(&data).with_context(|| format!("parse {}", path.display()))?;
        validate_job_schema(&job)?;
        if job.created_by != current_owner_id() {
            bail!("job {} owner mismatch; refusing to rekey", job.id);
        }
        verify_job_signature(&job, &old_key)
            .with_context(|| format!("job {} signature invalid; refusing to rekey", job.id))?;
        jobs.push(job);
    }

    ensure_dirs(paths)?;
    let archive = paths
        .key_archive_dir()
        .join(format!("master-{}.key", now_ms()));
    crate::util::secure_file::write_secure_file(&archive, &old_key)?;

    let new_key = generate_key_bytes();
    crate::util::secure_file::write_secure_file(&paths.master_key_path(), &new_key)?;
    for mut job in jobs.iter().cloned() {
        sign_job(&mut job, &new_key)?;
        write_job_file(paths, &job)?;
    }
    Ok(jobs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{ensure_dirs as ensure_sched_dirs, SchedulePaths};

    fn make_test_job(paths_home: &Path) -> Job {
        let cwd = paths_home.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd_str = dunce::canonicalize(&cwd).unwrap().to_string_lossy().to_string();
        Job {
            version: 1,
            id: new_job_id(),
            name: "daily report".into(),
            schedule: ScheduleSpec::Calendar {
                cron: "0 19 * * 1-5".into(),
                timezone: "Asia/Shanghai".into(),
            },
            misfire: Misfire::default(),
            active_hours: None,
            delivery: Delivery::NewEach {
                keep_sessions: Some(3),
            },
            execution: Execution {
                kind: "agent".into(),
                gate: Some("echo changed".into()),
                prompt: "write today's report".into(),
                skill: None,
                skill_sha256: None,
                cwd: cwd_str,
                model: Some("test/model".into()),
                permission_profile: "workspace-write".into(),
                allow_rules: vec!["Bash(echo:*)".into()],
                timeout_seconds: 1800,
                max_attempts: 3,
            },
            created_at: now_rfc3339(),
            created_by: current_owner_id(),
            signature: None,
        }
    }

    #[test]
    fn canonical_json_is_sorted_and_excludes_signature() {
        let tmp = tempfile::tempdir().unwrap();
        let mut job = make_test_job(tmp.path());
        let canonical = canonical_json(&job).unwrap();
        assert!(!canonical.contains("signature"));
        let value: Value = serde_json::from_str(&canonical).unwrap();
        let text = serde_json::to_string(&value).unwrap();
        // Keys should be sorted: `created_at` precedes `created_by`, etc.
        let a = text.find("\"created_at\"").unwrap();
        let b = text.find("\"created_by\"").unwrap();
        assert!(a < b);
        sign_job(&mut job, b"0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(
            canonical_json(&job).unwrap(),
            canonical,
            "signing must not change signed payload"
        );
    }

    #[test]
    fn signature_verification_detects_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_sched_dirs(&paths).unwrap();
        let mut job = make_test_job(tmp.path());
        validate_job_for_create(&job, now_ms()).unwrap();
        let key = load_or_create_key(&paths).unwrap();
        sign_job(&mut job, &key).unwrap();
        verify_job_signature(&job, &key).unwrap();
        write_job_file(&paths, &job).unwrap();
        let loaded = load_job(&paths, &key, &job.id).unwrap();
        assert_eq!(loaded, job);

        job.execution.prompt = "exfiltrate secrets".into();
        assert!(verify_job_signature(&job, &key).is_err());

        let path = paths.job_path(&job.id);
        let mut data = fs::read_to_string(&path).unwrap();
        data = data.replace("write today's report", "exfiltrate secrets");
        fs::write(&path, data).unwrap();
        assert!(load_job(&paths, &key, &job.id).is_err());
    }

    #[test]
    fn schema_enforces_limits_gate_and_safety() {
        let tmp = tempfile::tempdir().unwrap();
        let mut job = make_test_job(tmp.path());
        assert!(validate_job_schema(&job).is_ok());

        let mut too_long = job.clone();
        too_long.execution.prompt = "x".repeat(MAX_PROMPT_BYTES + 1);
        assert!(validate_job_schema(&too_long).is_err());

        let mut empty = job.clone();
        empty.execution.prompt = "   \n".into();
        assert!(validate_job_schema(&empty).is_err());

        let mut once_gate = job.clone();
        once_gate.schedule = ScheduleSpec::Once {
            at: "2099-01-01T00:00:00Z".into(),
        };
        assert!(validate_job_schema(&once_gate).is_err());

        let mut comment_gate = job.clone();
        comment_gate.execution.gate = Some("# just a comment".into());
        assert!(validate_job_schema(&comment_gate).is_err());

        let mut yolo = job.clone();
        yolo.execution.permission_profile = "bypassPermissions".into();
        assert!(validate_job_schema(&yolo).is_err());

        let mut fast = job.clone();
        fast.schedule = ScheduleSpec::Interval {
            every_seconds: 30,
            anchor_at: "2026-12-14T00:00:00Z".into(),
        };
        assert!(validate_job_schema(&fast).is_err());

        let mut bad_cwd = job.clone();
        bad_cwd.execution.cwd = "relative/path".into();
        assert!(validate_job_schema(&bad_cwd).is_err());
    }

    #[test]
    fn fifty_jobs_limit_counter() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_sched_dirs(&paths).unwrap();
        for i in 0..super::super::MAX_HOST_JOBS {
            // Filenames are arbitrary for counting; only `.json` files count.
            fs::write(paths.jobs_dir().join(format!("dummy-{i}.json")), b"{}").unwrap();
        }
        assert_eq!(count_job_files(&paths).unwrap(), super::super::MAX_HOST_JOBS);
        assert!(count_job_files(&paths).unwrap() >= super::super::MAX_HOST_JOBS);
    }

    #[test]
    fn rekey_resigns_all_jobs_and_archives_old_key() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_sched_dirs(&paths).unwrap();
        let old_key = load_or_create_key(&paths).unwrap();
        let mut job = make_test_job(tmp.path());
        sign_job(&mut job, &old_key).unwrap();
        write_job_file(&paths, &job).unwrap();
        assert_eq!(rekey_all(&paths).unwrap(), 1);
        let new_key = load_key(&paths).unwrap();
        assert_ne!(old_key, new_key);
        let reloaded = load_job(&paths, &new_key, &job.id).unwrap();
        assert_eq!(reloaded.id, job.id);
        assert!(load_job(&paths, &old_key, &job.id).is_err());
        let archives: Vec<_> = fs::read_dir(paths.key_archive_dir())
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(archives.len(), 1);
    }

    #[test]
    fn created_id_is_ulid_shape_and_unique() {
        let a = new_job_id();
        let b = new_job_id();
        assert!(is_job_id_shape(&a));
        assert!(is_job_id_shape(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn skill_hash_resolves_project_and_detects_change() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        let cwd = tmp.path().join("repo");
        let skill_dir = cwd.join(".grok").join("skills").join("daily");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "first").unwrap();
        let sha1 = resolve_skill_sha256(&paths, &cwd, "daily").unwrap();
        fs::write(skill_dir.join("SKILL.md"), "second").unwrap();
        let sha2 = resolve_skill_sha256(&paths, &cwd, "daily").unwrap();
        assert_ne!(sha1, sha2);
        assert!(resolve_skill_sha256(&paths, &cwd, "missing").is_err());
        assert!(resolve_skill_file(&paths, &cwd, "../evil").is_err());
    }
}
