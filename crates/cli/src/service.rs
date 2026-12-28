//! OS background service helpers (`systemd --user` on Linux, Task Scheduler on Windows).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use filesortify_core::{format_duration, WatchMode};
use serde::Serialize;

/// Status returned by `filesortify service status`.
#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatus {
    /// Platform service backend (`systemd-user` or `task-scheduler`).
    pub backend: &'static str,
    /// Whether the unit/task definition exists.
    pub installed: bool,
    /// Additional backend status output.
    pub detail: String,
}

/// Render a `systemd --user` one-shot service unit (0 MB idle RAM between ticks).
pub fn render_systemd_oneshot_service(exec_path: &str) -> String {
    format!(
        "[Unit]\n\
         Description=FileSortify one-shot folder sweep\n\n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={exec_path} run\n\
         Nice=19\n\
         IOSchedulingClass=idle\n"
    )
}

/// Render a `systemd --user` timer unit triggering sweeps on the configured interval.
pub fn render_systemd_timer(interval: Duration) -> String {
    let secs = interval.as_secs();
    let label = format_duration(interval);
    format!(
        "[Unit]\n\
         Description=Run FileSortify every {label}\n\n\
         [Timer]\n\
         OnBootSec=5min\n\
         OnUnitActiveSec={secs}s\n\
         AccuracySec=30s\n\
         Persistent=false\n\n\
         [Install]\n\
         WantedBy=timers.target\n"
    )
}

/// Render a `systemd --user` persistent hybrid daemon service unit.
pub fn render_systemd_daemon_service(exec_path: &str, interval: Duration) -> String {
    let label = format_duration(interval);
    format!(
        "[Unit]\n\
         Description=FileSortify calm deferred watchdog daemon ({label})\n\n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec_path} watch --mode hybrid --interval {label}\n\
         Restart=on-failure\n\
         RestartSec=30s\n\
         Nice=19\n\
         IOSchedulingClass=idle\n\n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// Install the background service/timer for the current OS.
pub fn install(interval: Duration, mode: WatchMode) -> Result<String> {
    let exe =
        std::env::current_exe().context("failed to resolve current filesortify executable path")?;
    let exe_str = exe.to_string_lossy();

    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use std::process::Command;

        let unit_dir = systemd_user_dir()?;
        fs::create_dir_all(&unit_dir)
            .with_context(|| format!("failed to create {}", unit_dir.display()))?;

        let service_path = unit_dir.join("filesortify.service");
        let timer_path = unit_dir.join("filesortify.timer");

        match mode {
            WatchMode::Timer => {
                fs::write(&service_path, render_systemd_oneshot_service(&exe_str))?;
                fs::write(&timer_path, render_systemd_timer(interval))?;
                let _ = Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .status();
                let status = Command::new("systemctl")
                    .args(["--user", "enable", "--now", "filesortify.timer"])
                    .status()
                    .context("failed to invoke systemctl --user")?;
                if !status.success() {
                    bail!("systemctl --user enable --now filesortify.timer exited with {status}");
                }
                Ok(format!(
                    "Installed systemd --user timer ({}) at {}",
                    format_duration(interval),
                    timer_path.display()
                ))
            }
            WatchMode::Hybrid => {
                if timer_path.exists() {
                    let _ = Command::new("systemctl")
                        .args(["--user", "disable", "--now", "filesortify.timer"])
                        .status();
                    let _ = fs::remove_file(&timer_path);
                }
                fs::write(
                    &service_path,
                    render_systemd_daemon_service(&exe_str, interval),
                )?;
                let _ = Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .status();
                let status = Command::new("systemctl")
                    .args(["--user", "enable", "--now", "filesortify.service"])
                    .status()
                    .context("failed to invoke systemctl --user")?;
                if !status.success() {
                    bail!("systemctl --user enable --now filesortify.service exited with {status}");
                }
                Ok(format!(
                    "Installed systemd --user hybrid daemon ({}) at {}",
                    format_duration(interval),
                    service_path.display()
                ))
            }
        }
    }

    #[cfg(windows)]
    {
        use std::process::Command;
        let minutes = (interval.as_secs() / 60).max(1);
        let tr = match mode {
            WatchMode::Timer => format!("\"{exe_str}\" run"),
            WatchMode::Hybrid => format!(
                "\"{exe_str}\" watch --mode hybrid --interval {}",
                format_duration(interval)
            ),
        };
        let status = Command::new("schtasks")
            .args([
                "/Create",
                "/F",
                "/SC",
                "MINUTE",
                "/MO",
                &minutes.to_string(),
                "/TN",
                "FileSortify",
                "/TR",
                &tr,
            ])
            .status()
            .context("failed to invoke schtasks")?;
        if !status.success() {
            bail!("schtasks /Create exited with {status}");
        }
        Ok(format!(
            "Installed Windows Task Scheduler job 'FileSortify' (every {minutes}m)"
        ))
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (exe_str, interval, mode);
        bail!("service installation is currently supported on Linux (systemd --user) and Windows (Task Scheduler)");
    }
}

/// Uninstall the background service/timer for the current OS.
pub fn uninstall() -> Result<String> {
    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use std::process::Command;

        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "filesortify.timer"])
            .status();
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "filesortify.service"])
            .status();

        let unit_dir = systemd_user_dir()?;
        let _ = fs::remove_file(unit_dir.join("filesortify.timer"));
        let _ = fs::remove_file(unit_dir.join("filesortify.service"));

        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();

        Ok("Removed FileSortify systemd --user units".to_string())
    }

    #[cfg(windows)]
    {
        use std::process::Command;
        let status = Command::new("schtasks")
            .args(["/Delete", "/F", "/TN", "FileSortify"])
            .status()
            .context("failed to invoke schtasks")?;
        if !status.success() {
            bail!("schtasks /Delete exited with {status}");
        }
        Ok("Removed Windows Task Scheduler job 'FileSortify'".to_string())
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        bail!("service uninstall is currently supported on Linux and Windows");
    }
}

/// Inspect background service/timer installation status.
pub fn status() -> Result<ServiceStatus> {
    #[cfg(target_os = "linux")]
    {
        use std::process::Command;
        let unit_dir = systemd_user_dir()?;
        let timer = unit_dir.join("filesortify.timer");
        let service = unit_dir.join("filesortify.service");
        let installed = timer.exists() || service.exists();
        let target = if timer.exists() {
            "filesortify.timer"
        } else {
            "filesortify.service"
        };
        let detail = if installed {
            Command::new("systemctl")
                .args(["--user", "is-active", target])
                .output()
                .map_or_else(
                    |_| format!("{target} installed"),
                    |o| {
                        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        if s.is_empty() {
                            format!("{target}: unknown")
                        } else {
                            format!("{target}: {s}")
                        }
                    },
                )
        } else {
            "not installed".to_string()
        };
        Ok(ServiceStatus {
            backend: "systemd-user",
            installed,
            detail,
        })
    }

    #[cfg(windows)]
    {
        use std::process::Command;
        let out = Command::new("schtasks")
            .args(["/Query", "/TN", "FileSortify"])
            .output()
            .context("failed to invoke schtasks")?;
        Ok(ServiceStatus {
            backend: "task-scheduler",
            installed: out.status.success(),
            detail: if out.status.success() {
                "active".to_string()
            } else {
                "not installed".to_string()
            },
        })
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Ok(ServiceStatus {
            backend: "unsupported",
            installed: false,
            detail: "unsupported OS".to_string(),
        })
    }
}

#[cfg(target_os = "linux")]
fn systemd_user_dir() -> Result<std::path::PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Ok(std::path::PathBuf::from(xdg).join("systemd/user"));
        }
    }
    let home = std::env::var("HOME").context("HOME environment variable is not set")?;
    Ok(std::path::PathBuf::from(home).join(".config/systemd/user"))
}
