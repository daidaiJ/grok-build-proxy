mod acp;
mod core;
mod runtime;
mod server;
pub mod types;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub bind: String,
    pub secret: String,
    pub cwd: PathBuf,
    pub agent_bin: Option<PathBuf>,
    pub agent_args: Vec<String>,
}

fn home_dir() -> PathBuf {
    if let Ok(home) = std::env::var("USERPROFILE") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn default_token_file() -> PathBuf {
    home_dir().join(".grok").join("gateway-token")
}

/// Resolves the gateway bearer token: explicit value first, then the persisted
/// token file, then a freshly generated 64-hex token written to the file.
pub fn resolve_secret(explicit: Option<&str>, token_file: &Path) -> Result<String> {
    if let Some(value) = explicit {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if token_file.exists() {
        let content = fs::read_to_string(token_file)
            .with_context(|| format!("failed to read token file {}", token_file.display()))?;
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let raw = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    if let Some(parent) = token_file.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    fs::write(token_file, format!("{raw}\n"))
        .with_context(|| format!("failed to write token file {}", token_file.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(token_file, fs::Permissions::from_mode(0o600));
    }
    Ok(raw)
}

fn local_lan_ip() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_unspecified() {
        None
    } else {
        Some(ip.to_string())
    }
}

pub(crate) fn pairing_host(bind_ip: std::net::IpAddr) -> String {
    if bind_ip.is_unspecified() {
        local_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string())
    } else {
        bind_ip.to_string()
    }
}

pub async fn run_gateway(config: GatewayConfig) -> Result<()> {
    let mut config = config;
    if !config.cwd.is_absolute() {
        let base = std::env::current_dir().context("resolve current directory")?;
        config.cwd = base.join(&config.cwd);
    }
    let gateway = runtime::Gateway::start(config.clone()).await?;
    let result = server::serve(gateway.clone(), &config.bind).await;
    gateway.shutdown();
    result
}
