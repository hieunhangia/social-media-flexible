use std::time::Duration;

use smf_core::core::cancel::CancelToken;
use smf_core::core::error::AppError;
use smf_core::tools::update_gallery_dl;
use smf_core::tools::update_ytdlp;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolUpdateReport {
    pub ytdlp_updated: bool,
    pub gallery_dl_updated: bool,
    pub errors: Vec<String>,
}

pub async fn run_tool_update_cycle(
    ytdlp_path: &str,
    gallery_dl_path: &str,
    cancel: CancelToken,
) -> ToolUpdateReport {
    tracing::info!("Starting scheduled tool update check (yt-dlp, gallery-dl)");
    let mut report = ToolUpdateReport::default();

    match update_ytdlp(ytdlp_path, cancel.clone()).await {
        Ok(res) if res.updated => {
            tracing::info!(
                "Updated yt-dlp ({} -> {})",
                res.previous_version.as_deref().unwrap_or("unknown"),
                res.current_version.as_deref().unwrap_or("unknown"),
            );
            report.ytdlp_updated = true;
        }
        Ok(res) => {
            tracing::info!(
                "yt-dlp is already up to date ({})",
                res.current_version.as_deref().unwrap_or("unknown"),
            );
        }
        Err(AppError::Canceled(_)) => {
            tracing::info!("Scheduled tool update canceled during yt-dlp update");
            return report;
        }
        Err(err) => {
            tracing::warn!("Scheduled yt-dlp update failed: {err}");
            report.errors.push(format!("yt-dlp: {err}"));
        }
    }

    if cancel.is_canceled() {
        return report;
    }

    match update_gallery_dl(gallery_dl_path, cancel).await {
        Ok(res) if res.updated => {
            tracing::info!(
                "Updated gallery-dl ({} -> {})",
                res.previous_version.as_deref().unwrap_or("unknown"),
                res.current_version.as_deref().unwrap_or("unknown"),
            );
            report.gallery_dl_updated = true;
        }
        Ok(res) => {
            tracing::info!(
                "gallery-dl is already up to date ({})",
                res.current_version.as_deref().unwrap_or("unknown"),
            );
        }
        Err(AppError::Canceled(_)) => {
            tracing::info!("Scheduled tool update canceled during gallery-dl update");
            return report;
        }
        Err(err) => {
            tracing::warn!("Scheduled gallery-dl update failed: {err}");
            report.errors.push(format!("gallery-dl: {err}"));
        }
    }

    report
}

pub fn spawn_tool_update_task(
    ytdlp_path: String,
    gallery_dl_path: String,
    interval: Duration,
    cancel: CancelToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    let _ = run_tool_update_cycle(
                        &ytdlp_path,
                        &gallery_dl_path,
                        cancel.clone(),
                    )
                    .await;
                }
            }
        }
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use smf_core::core::cancel::cancel_pair;
    use uuid::Uuid;

    use super::*;

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, body).expect("write script");
        let mut perms = std::fs::metadata(path).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod");
    }

    #[tokio::test]
    async fn run_tool_update_cycle_continues_to_gallery_dl_when_ytdlp_fails() {
        let base = std::env::temp_dir().join(format!("smf-updater-cycle-{}", Uuid::new_v4()));
        let venv_bin = base.join("venv").join("bin");
        std::fs::create_dir_all(&venv_bin).expect("mkdir venv/bin");

        let ytdlp = base.join("yt-dlp");
        write_exec(
            &ytdlp,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo '2026.01.01'\n  exit 0\nfi\necho 'network error' >&2\nexit 1\n",
        );

        let ver_file = base.join("gdl-ver");
        std::fs::write(&ver_file, "1.27.0\n").expect("write ver");

        let gdl = venv_bin.join("gallery-dl");
        let py = venv_bin.join("python3");
        write_exec(
            &gdl,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  cat \"{ver}\"\n  exit 0\nfi\nexit 1\n",
                ver = ver_file.display()
            ),
        );
        write_exec(
            &py,
            &format!(
                "#!/bin/sh\necho '1.28.0' > \"{ver}\"\necho 'Successfully installed gallery-dl-1.28.0'\nexit 0\n",
                ver = ver_file.display()
            ),
        );

        let (_handle, token) = cancel_pair();
        let report =
            run_tool_update_cycle(&ytdlp.to_string_lossy(), &gdl.to_string_lossy(), token).await;

        assert!(!report.ytdlp_updated);
        assert!(report.gallery_dl_updated);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("yt-dlp"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
