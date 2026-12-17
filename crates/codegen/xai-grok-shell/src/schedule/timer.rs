//! OS timer installation for the per-minute `run-due` tick.
//! Windows: schtasks; Linux: systemd user timer; macOS: launchd agent.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::engine::sanitize_component;
use super::{ensure_dirs, SchedulePaths};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimerSpec {
    pub platform: String,
    pub task_name: String,
    pub install_command: String,
    pub uninstall_command: String,
}

/// `GrokSchedule-<SID/UID>` per-user task name.
pub fn timer_task_name(owner: &str) -> String {
    format!("GrokSchedule-{}", sanitize_component(owner))
}

fn canonical_exe(exe: &Path) -> PathBuf {
    dunce::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf())
}

fn user_home(paths: &SchedulePaths) -> PathBuf {
    paths
        .home()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.home().to_path_buf())
}

#[cfg(windows)]
fn win_task_tr(exe: &Path) -> String {
    format!("\"{}\" schedule run-due", exe.display())
}

#[cfg(not(windows))]
fn unix_log_path(paths: &SchedulePaths) -> PathBuf {
    paths.logs_dir().join("schedule-timer.log")
}

#[cfg(target_os = "linux")]
fn systemd_unit_dir(paths: &SchedulePaths) -> PathBuf {
    user_home(paths)
        .join(".config")
        .join("systemd")
        .join("user")
}

#[cfg(target_os = "linux")]
fn service_unit(exe: &Path, paths: &SchedulePaths) -> String {
    let log = unix_log_path(paths).to_string_lossy().to_string();
    format!(
        "[Unit]\nDescription=Grok scheduled jobs tick\n\n[Service]\nType=oneshot\nExecStart={} schedule run-due\nStandardOutput=append:{}\nStandardError=append:{}\n",
        exe.display(),
        log,
        log
    )
}

#[cfg(target_os = "linux")]
fn timer_unit() -> String {
    "[Unit]\nDescription=Run Grok scheduled jobs every minute\n\n[Timer]\nOnCalendar=*-*-* *:*:00\nAccuracySec=5s\nPersistent=false\n\n[Install]\nWantedBy=timers.target\n".to_string()
}

#[cfg(target_os = "macos")]
fn launchd_label() -> String {
    format!("com.grok.schedule.{}", sanitize_component(&super::job::current_owner_id()))
}

#[cfg(target_os = "macos")]
fn launchd_plist_path(paths: &SchedulePaths) -> PathBuf {
    user_home(paths)
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", launchd_label()))
}

#[cfg(target_os = "macos")]
fn launchd_plist(exe: &Path, paths: &SchedulePaths) -> String {
    let log = unix_log_path(paths).to_string_lossy().to_string();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{}</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>schedule</string>\n    <string>run-due</string>\n  </array>\n  <key>StartInterval</key><integer>60</integer>\n  <key>RunAtLoad</key><false/>\n  <key>StandardOutPath</key><string>{}</string>\n  <key>StandardErrorPath</key><string>{}</string>\n</dict>\n</plist>\n",
        launchd_label(),
        exe.display(),
        log,
        log
    )
}

/// Build the install/uninstall plan (display strings) for this platform.
pub fn timer_spec(paths: &SchedulePaths, exe: &Path) -> Result<TimerSpec> {
    let exe = canonical_exe(exe);
    let task_name = timer_task_name(&super::job::current_owner_id());

    #[cfg(windows)]
    {
        let tr = win_task_tr(&exe);
        let install_command = format!(
            "schtasks /Create /SC MINUTE /MO 1 /TN \"{task_name}\" /TR \"{}\" /F",
            tr.replace('"', "\\\"")
        );
        let uninstall_command = format!("schtasks /Delete /TN \"{task_name}\" /F");
        return Ok(TimerSpec {
            platform: "windows-schtasks".to_string(),
            task_name,
            install_command,
            uninstall_command,
        });
    }

    #[cfg(target_os = "linux")]
    {
        let unit_dir = systemd_unit_dir(paths);
        let _ = unit_dir;
        let install_command = format!(
            "systemctl --user daemon-reload && systemctl --user enable --now grok-schedule.timer  # ExecStart={} schedule run-due",
            exe.display()
        );
        let uninstall_command =
            "systemctl --user disable --now grok-schedule.timer".to_string();
        return Ok(TimerSpec {
            platform: "linux-systemd-user".to_string(),
            task_name: "grok-schedule.timer".to_string(),
            install_command,
            uninstall_command,
        });
    }

    #[cfg(target_os = "macos")]
    {
        let plist = launchd_plist_path(paths);
        let install_command = format!(
            "launchctl load -w {}  # StartInterval=60; {} schedule run-due",
            plist.display(),
            exe.display()
        );
        let uninstall_command = format!("launchctl unload -w {}", plist.display());
        return Ok(TimerSpec {
            platform: "macos-launchd".to_string(),
            task_name: task_name.clone(),
            install_command,
            uninstall_command,
        });
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = &task_name;
        let _ = paths;
        let _ = exe;
        Ok(TimerSpec {
            platform: "unsupported".to_string(),
            task_name,
            install_command: String::new(),
            uninstall_command: String::new(),
        })
    }
}

fn canonical_exe_is_file(exe: &Path) -> Result<()> {
    if !exe.is_file() {
        anyhow::bail!("runner binary not found: {}", exe.display());
    }
    Ok(())
}

/// Idempotently install the per-user timer.
pub fn install_timer(paths: &SchedulePaths, exe: &Path) -> Result<TimerSpec> {
    ensure_dirs(paths)?;
    let exe = canonical_exe(exe);
    canonical_exe_is_file(&exe)?;
    let spec = timer_spec(paths, &exe)?;

    #[cfg(windows)]
    {
        let tr = win_task_tr(&exe);
        let output = Command::new("schtasks")
            .args([
                "/Create",
                "/SC",
                "MINUTE",
                "/MO",
                "1",
                "/TN",
                &spec.task_name,
                "/TR",
                &tr,
                "/F",
            ])
            .output()
            .context("run schtasks /Create")?;
        if !output.status.success() {
            anyhow::bail!(
                "schtasks /Create failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        return Ok(spec);
    }

    #[cfg(target_os = "linux")]
    {
        let dir = systemd_unit_dir(paths);
        xai_grok_config::create_dir_all_owner_only(&dir)?;
        let service_path = dir.join("grok-schedule.service");
        let timer_path = dir.join("grok-schedule.timer");
        let service = service_unit(&exe, paths);
        let timer = timer_unit();
        crate::util::secure_file::write_secure_file(&service_path, service.as_bytes())?;
        crate::util::secure_file::write_secure_file(&timer_path, timer.as_bytes())?;
        let reload = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output()
            .context("run systemctl --user daemon-reload")?;
        if !reload.status.success() {
            anyhow::bail!(
                "systemctl --user daemon-reload failed: {}",
                String::from_utf8_lossy(&reload.stderr).trim()
            );
        }
        let enable = Command::new("systemctl")
            .args(["--user", "enable", "--now", "grok-schedule.timer"])
            .output()
            .context("run systemctl --user enable --now grok-schedule.timer")?;
        if !enable.status.success() {
            anyhow::bail!(
                "systemctl --user enable failed: {}",
                String::from_utf8_lossy(&enable.stderr).trim()
            );
        }
        return Ok(spec);
    }

    #[cfg(target_os = "macos")]
    {
        let plist_path = launchd_plist_path(paths);
        if let Some(parent) = plist_path.parent() {
            xai_grok_config::create_dir_all_owner_only(parent)?;
        }
        let plist = launchd_plist(&exe, paths);
        crate::util::secure_file::write_secure_file(&plist_path, plist.as_bytes())?;
        let load = Command::new("launchctl")
            .args(["load", "-w"])
            .arg(&plist_path)
            .output()
            .context("run launchctl load")?;
        if !load.status.success() {
            anyhow::bail!(
                "launchctl load failed: {}",
                String::from_utf8_lossy(&load.stderr).trim()
            );
        }
        return Ok(spec);
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = &spec;
        anyhow::bail!("timer installation is not supported on this platform");
    }
}

/// Remove the per-user timer; jobs and runs are kept.
pub fn uninstall_timer(paths: &SchedulePaths, exe: &Path) -> Result<TimerSpec> {
    let exe = canonical_exe(exe);
    let spec = timer_spec(paths, &exe)?;

    #[cfg(windows)]
    {
        let output = Command::new("schtasks")
            .args(["/Delete", "/TN", &spec.task_name, "/F"])
            .output()
            .context("run schtasks /Delete")?;
        if !output.status.success() {
            anyhow::bail!(
                "schtasks /Delete failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        return Ok(spec);
    }

    #[cfg(target_os = "linux")]
    {
        let disable = Command::new("systemctl")
            .args(["--user", "disable", "--now", "grok-schedule.timer"])
            .output()
            .context("run systemctl --user disable")?;
        if !disable.status.success() {
            // Best-effort: remove unit files either way.
            tracing::warn!(
                stderr = %String::from_utf8_lossy(&disable.stderr),
                "systemctl --user disable returned non-zero"
            );
        }
        let dir = systemd_unit_dir(paths);
        let _ = std::fs::remove_file(dir.join("grok-schedule.service"));
        let _ = std::fs::remove_file(dir.join("grok-schedule.timer"));
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
        return Ok(spec);
    }

    #[cfg(target_os = "macos")]
    {
        let plist_path = launchd_plist_path(paths);
        let unload = Command::new("launchctl")
            .args(["unload", "-w"])
            .arg(&plist_path)
            .output()
            .context("run launchctl unload")?;
        if !unload.status.success() {
            tracing::warn!(
                stderr = %String::from_utf8_lossy(&unload.stderr),
                "launchctl unload returned non-zero"
            );
        }
        let _ = std::fs::remove_file(&plist_path);
        return Ok(spec);
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = &spec;
        anyhow::bail!("timer uninstall is not supported on this platform");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_name_is_scoped_per_owner() {
        assert_eq!(timer_task_name("S-1-5-21-1001"), "GrokSchedule-S-1-5-21-1001");
        assert_eq!(timer_task_name("1000"), "GrokSchedule-1000");
        assert_eq!(timer_task_name("a/b"), "GrokSchedule-a_b");
    }

    #[test]
    fn spec_mentions_run_due_and_platform() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path().join(".grok"));
        let exe = tmp.path().join("grok2");
        std::fs::write(&exe, b"fake").unwrap();
        let spec = timer_spec(&paths, &exe).unwrap();
        assert!(spec.platform.contains("windows")
            || spec.platform.contains("linux")
            || spec.platform.contains("macos")
            || spec.platform == "unsupported");
        #[cfg(windows)]
        {
            assert!(spec.install_command.contains("schtasks /Create"));
            assert!(spec.install_command.contains("schedule run-due"));
            assert!(spec.uninstall_command.contains("schtasks /Delete"));
        }
    }
}
