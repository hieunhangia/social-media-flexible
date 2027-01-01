use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_OUTPUT_CHARS: usize = 1000;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryStatus {
    pub available: bool,
    pub path: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinariesStatus {
    pub yt_dlp: BinaryStatus,
    pub gallery_dl: BinaryStatus,
    pub ffmpeg: BinaryStatus,
    pub deno: BinaryStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolUpdateResult {
    pub tool: &'static str,
    pub updated: bool,
    pub previous_version: Option<String>,
    pub current_version: Option<String>,
    pub output: String,
}

pub fn new_background_command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn platform_exe_name(base_name: &str) -> String {
    #[cfg(windows)]
    {
        if base_name.to_ascii_lowercase().ends_with(".exe") {
            base_name.to_owned()
        } else {
            format!("{base_name}.exe")
        }
    }
    #[cfg(not(windows))]
    {
        base_name.to_owned()
    }
}

pub const APP_DATA_SUBDIR: &str = "data";
pub const TOOLS_SUBDIR: &str = "tools";
pub const YTDLP_PLUGINS_SUBDIR: &str = "yt-dlp-plugins";
pub const BGUTIL_POT_PLUGIN_FILENAME: &str = "bgutil-ytdlp-pot-provider-rs.zip";

pub fn resolve_app_data_dir() -> PathBuf {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return app_data_dir_in_dir(exe_dir);
    }

    PathBuf::from(APP_DATA_SUBDIR)
}

pub fn app_data_dir_in_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join(APP_DATA_SUBDIR)
}

pub fn resolve_bundled_tool_path(base_name: &str) -> String {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return bundled_tool_path_in_dir(exe_dir, base_name);
    }

    PathBuf::from(APP_DATA_SUBDIR)
        .join(TOOLS_SUBDIR)
        .join(platform_exe_name(base_name))
        .to_string_lossy()
        .into_owned()
}

pub fn resolve_bundled_ytdlp_plugins_dir() -> PathBuf {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return bundled_ytdlp_plugins_dir_in_dir(exe_dir);
    }

    PathBuf::from(APP_DATA_SUBDIR)
        .join(TOOLS_SUBDIR)
        .join(YTDLP_PLUGINS_SUBDIR)
}

pub fn bundled_tool_path_in_dir(exe_dir: &Path, base_name: &str) -> String {
    app_data_dir_in_dir(exe_dir)
        .join(TOOLS_SUBDIR)
        .join(platform_exe_name(base_name))
        .to_string_lossy()
        .into_owned()
}

pub fn bundled_ytdlp_plugins_dir_in_dir(exe_dir: &Path) -> PathBuf {
    app_data_dir_in_dir(exe_dir)
        .join(TOOLS_SUBDIR)
        .join(YTDLP_PLUGINS_SUBDIR)
}

pub async fn probe_binary(program: &str, version_arg: &str) -> BinaryStatus {
    let mut cmd = new_background_command(program);
    cmd.arg(version_arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => output,
        _ => {
            return BinaryStatus {
                available: false,
                path: program.to_string(),
                version: None,
            };
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned);

    BinaryStatus {
        available: true,
        path: program.to_string(),
        version,
    }
}

pub async fn probe_all_binaries(
    ytdlp_path: &str,
    gallery_dl_path: &str,
    ffmpeg_path: &str,
    deno_path: &str,
) -> BinariesStatus {
    let (yt_dlp, gallery_dl, ffmpeg, deno) = tokio::join!(
        probe_binary(ytdlp_path, "--version"),
        probe_binary(gallery_dl_path, "--version"),
        probe_binary(ffmpeg_path, "-version"),
        probe_binary(deno_path, "--version"),
    );
    BinariesStatus {
        yt_dlp,
        gallery_dl,
        ffmpeg,
        deno,
    }
}

async fn run_update_command(
    program: &str,
    args: &[&str],
    label: &str,
    cancel: &CancelToken,
) -> Result<String, AppError> {
    let mut cmd = new_background_command(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        AppError::ExternalTool(format!("failed to spawn {label} updater '{program}': {err}"))
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let status = tokio::select! {
        wait_res = child.wait() => {
            wait_res.map_err(|err| {
                stdout_task.abort();
                stderr_task.abort();
                AppError::ExternalTool(format!("failed waiting for {label} update: {err}"))
            })?
        }
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::Canceled(format!("{label} update canceled")));
        }
        _ = tokio::time::sleep(UPDATE_TIMEOUT) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::ExternalTool(format!(
                "{label} update timed out after {}s",
                UPDATE_TIMEOUT.as_secs()
            )));
        }
    };

    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    let combined = combine_and_trim_output(&stdout, &stderr);

    if !status.success() {
        let detail = if combined.is_empty() {
            format!("{label} update exited with status {status}")
        } else {
            format!("{label} update exited with status {status}: {combined}")
        };
        return Err(AppError::ExternalTool(detail));
    }

    Ok(combined)
}

pub async fn update_ytdlp(
    ytdlp_path: &str,
    cancel: CancelToken,
) -> Result<ToolUpdateResult, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp update canceled".to_owned()));
    }

    let previous_version = probe_binary(ytdlp_path, "--version").await.version;
    let output = run_update_command(ytdlp_path, &["-U"], "yt-dlp", &cancel).await?;
    let current_version = probe_binary(ytdlp_path, "--version").await.version;

    let updated = match (&previous_version, &current_version) {
        (Some(prev), Some(curr)) => prev != curr,
        _ => !output.to_ascii_lowercase().contains("is up to date"),
    };

    Ok(ToolUpdateResult {
        tool: "yt-dlp",
        updated,
        previous_version,
        current_version,
        output,
    })
}

pub fn resolve_gallery_dl_updater_command(
    gallery_dl_path: &str,
) -> Result<(String, Vec<&'static str>), AppError> {
    let resolved =
        std::fs::canonicalize(gallery_dl_path).unwrap_or_else(|_| PathBuf::from(gallery_dl_path));
    let Some(parent) = resolved
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
    else {
        return Err(AppError::ExternalTool(format!(
            "cannot locate python/pip next to gallery-dl '{}'",
            resolved.display()
        )));
    };

    #[cfg(windows)]
    let python_candidates = ["python.exe", "python3.exe"];
    #[cfg(not(windows))]
    let python_candidates = ["python3", "python"];

    for name in python_candidates {
        let candidate = parent.join(name);
        if candidate.is_file() {
            return Ok((
                candidate.to_string_lossy().into_owned(),
                vec![
                    "-m",
                    "pip",
                    "install",
                    "--no-cache-dir",
                    "--disable-pip-version-check",
                    "--upgrade",
                    "gallery-dl",
                ],
            ));
        }
    }

    #[cfg(windows)]
    let pip_candidates = ["pip.exe", "pip3.exe"];
    #[cfg(not(windows))]
    let pip_candidates = ["pip3", "pip"];

    for name in pip_candidates {
        let candidate = parent.join(name);
        if candidate.is_file() {
            return Ok((
                candidate.to_string_lossy().into_owned(),
                vec![
                    "install",
                    "--no-cache-dir",
                    "--disable-pip-version-check",
                    "--upgrade",
                    "gallery-dl",
                ],
            ));
        }
    }

    Err(AppError::ExternalTool(format!(
        "cannot locate python/pip next to gallery-dl '{}'",
        resolved.display()
    )))
}

pub async fn update_gallery_dl(
    gallery_dl_path: &str,
    cancel: CancelToken,
) -> Result<ToolUpdateResult, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("gallery-dl update canceled".to_owned()));
    }

    let (program, args) = resolve_gallery_dl_updater_command(gallery_dl_path)?;
    let previous_version = probe_binary(gallery_dl_path, "--version").await.version;
    let output = run_update_command(&program, &args, "gallery-dl", &cancel).await?;
    let current_version = probe_binary(gallery_dl_path, "--version").await.version;

    let updated = match (&previous_version, &current_version) {
        (Some(prev), Some(curr)) => prev != curr,
        _ => output
            .to_ascii_lowercase()
            .contains("successfully installed"),
    };

    Ok(ToolUpdateResult {
        tool: "gallery-dl",
        updated,
        previous_version,
        current_version,
        output,
    })
}

fn combine_and_trim_output(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    let combined = match (out.trim(), err.trim()) {
        ("", "") => String::new(),
        (o, "") => o.to_owned(),
        ("", e) => e.to_owned(),
        (o, e) => format!("{o}\n{e}"),
    };
    if combined.chars().count() <= MAX_OUTPUT_CHARS {
        combined
    } else {
        combined.chars().take(MAX_OUTPUT_CHARS).collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::time::Instant;

    use uuid::Uuid;

    use super::*;
    use crate::core::cancel::cancel_pair;

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, body).expect("write script");
        let mut perms = std::fs::metadata(path).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod");
    }

    #[test]
    fn resolve_gallery_dl_updater_follows_symlink_to_venv_python3() {
        let base = make_temp_dir("smf-gdl-resolve");
        let bin_dir = base.join("bin");
        let venv_bin = base.join("venv").join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
        std::fs::create_dir_all(&venv_bin).expect("mkdir venv/bin");

        let real_gdl = venv_bin.join("gallery-dl");
        let link_gdl = bin_dir.join("gallery-dl");
        let venv_py = venv_bin.join("python3");
        write_exec(&real_gdl, "#!/bin/sh\necho 1.0.0\n");
        write_exec(&venv_py, "#!/bin/sh\nexit 0\n");
        symlink(&real_gdl, &link_gdl).expect("symlink");

        let (program, args) =
            resolve_gallery_dl_updater_command(&link_gdl.to_string_lossy()).expect("resolve");
        assert_eq!(
            program,
            std::fs::canonicalize(&venv_py)
                .expect("canon py")
                .to_string_lossy()
        );
        assert_eq!(
            args,
            vec![
                "-m",
                "pip",
                "install",
                "--no-cache-dir",
                "--disable-pip-version-check",
                "--upgrade",
                "gallery-dl",
            ]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_gallery_dl_updater_errors_without_python_or_pip() {
        let base = make_temp_dir("smf-gdl-no-py");
        let real_gdl = base.join("gallery-dl");
        write_exec(&real_gdl, "#!/bin/sh\necho 1.0.0\n");

        let err = resolve_gallery_dl_updater_command(&real_gdl.to_string_lossy())
            .expect_err("should fail without python/pip");
        assert!(matches!(err, AppError::ExternalTool(msg) if msg.contains("cannot locate python/pip")));

        let err_bare = resolve_gallery_dl_updater_command("nonexistent-gallery-dl")
            .expect_err("bare binary name has no parent dir");
        assert!(matches!(err_bare, AppError::ExternalTool(msg) if msg.contains("cannot locate python/pip")));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn update_ytdlp_detects_upgrade_and_up_to_date() {
        let base = make_temp_dir("smf-ytdlp-upd");
        let ver_file = base.join("ver");
        let ytdlp = base.join("yt-dlp");

        std::fs::write(&ver_file, "2026.01.01\n").expect("write ver");
        write_exec(
            &ytdlp,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  cat \"{ver}\"\n  exit 0\nfi\nif [ \"$1\" = \"-U\" ]; then\n  echo '2026.02.02' > \"{ver}\"\n  echo 'Updated yt-dlp to 2026.02.02'\n  exit 0\nfi\nexit 1\n",
                ver = ver_file.display()
            ),
        );

        let (_handle, token) = cancel_pair();
        let upgraded = update_ytdlp(&ytdlp.to_string_lossy(), token.clone())
            .await
            .expect("upgrade");
        assert_eq!(upgraded.tool, "yt-dlp");
        assert!(upgraded.updated);
        assert_eq!(upgraded.previous_version.as_deref(), Some("2026.01.01"));
        assert_eq!(upgraded.current_version.as_deref(), Some("2026.02.02"));
        assert!(upgraded.output.contains("Updated yt-dlp"));

        write_exec(
            &ytdlp,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  cat \"{ver}\"\n  exit 0\nfi\nif [ \"$1\" = \"-U\" ]; then\n  echo 'yt-dlp is up to date (2026.02.02)'\n  exit 0\nfi\nexit 1\n",
                ver = ver_file.display()
            ),
        );
        let unchanged = update_ytdlp(&ytdlp.to_string_lossy(), token)
            .await
            .expect("unchanged");
        assert_eq!(unchanged.tool, "yt-dlp");
        assert!(!unchanged.updated);
        assert_eq!(unchanged.previous_version.as_deref(), Some("2026.02.02"));
        assert_eq!(unchanged.current_version.as_deref(), Some("2026.02.02"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn update_gallery_dl_invokes_venv_python_pip_and_detects_upgrade() {
        let base = make_temp_dir("smf-gdl-upd");
        let bin_dir = base.join("bin");
        let venv_bin = base.join("venv").join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
        std::fs::create_dir_all(&venv_bin).expect("mkdir venv/bin");

        let ver_file = base.join("ver");
        let args_file = base.join("args");
        std::fs::write(&ver_file, "1.27.0\n").expect("write ver");

        let real_gdl = venv_bin.join("gallery-dl");
        let link_gdl = bin_dir.join("gallery-dl");
        let venv_py = venv_bin.join("python3");

        write_exec(
            &real_gdl,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  cat \"{ver}\"\n  exit 0\nfi\nexit 1\n",
                ver = ver_file.display()
            ),
        );
        write_exec(
            &venv_py,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{args}\"\necho '1.28.0' > \"{ver}\"\necho 'Successfully installed gallery-dl-1.28.0'\nexit 0\n",
                args = args_file.display(),
                ver = ver_file.display()
            ),
        );
        symlink(&real_gdl, &link_gdl).expect("symlink");

        let (_handle, token) = cancel_pair();
        let res = update_gallery_dl(&link_gdl.to_string_lossy(), token)
            .await
            .expect("update gallery-dl");
        assert_eq!(res.tool, "gallery-dl");
        assert!(res.updated);
        assert_eq!(res.previous_version.as_deref(), Some("1.27.0"));
        assert_eq!(res.current_version.as_deref(), Some("1.28.0"));

        let recorded_args: Vec<String> = std::fs::read_to_string(&args_file)
            .expect("read args")
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(
            recorded_args,
            vec![
                "-m",
                "pip",
                "install",
                "--no-cache-dir",
                "--disable-pip-version-check",
                "--upgrade",
                "gallery-dl",
            ]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn update_ytdlp_cancel_terminates_running_command_promptly() {
        let base = make_temp_dir("smf-ytdlp-cancel");
        let ytdlp = base.join("yt-dlp");
        write_exec(
            &ytdlp,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo '2026.01.01'\n  exit 0\nfi\nsleep 30\n",
        );

        let (handle, token) = cancel_pair();
        let started = Instant::now();
        let path = ytdlp.to_string_lossy().into_owned();
        let task = tokio::spawn(async move { update_ytdlp(&path, token).await });

        tokio::time::sleep(Duration::from_millis(150)).await;
        handle.cancel();

        let err = task
            .await
            .expect("join")
            .expect_err("expected canceled error");
        assert!(matches!(err, AppError::Canceled(_)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancellation took too long: {:?}",
            started.elapsed()
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
