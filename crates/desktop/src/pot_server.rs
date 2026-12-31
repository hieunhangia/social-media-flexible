use std::net::TcpListener;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use smf_core::tools::new_background_command;
use tokio::process::Child;
use tokio::sync::Mutex;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(6);
const POLL_INTERVAL: Duration = Duration::from_millis(150);
const PING_TIMEOUT: Duration = Duration::from_millis(500);

struct PotServerInner {
    base_url: String,
    child: Mutex<Option<Child>>,
}

impl Drop for PotServerInner {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.get_mut().take() {
            let _ = child.start_kill();
        }
    }
}

#[derive(Clone)]
pub struct PotServerHandle {
    inner: Arc<PotServerInner>,
}

impl std::fmt::Debug for PotServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PotServerHandle")
            .field("base_url", &self.inner.base_url)
            .finish()
    }
}

impl PotServerHandle {
    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    pub async fn start(binary_path: &Path) -> Result<Self, String> {
        let port = pick_free_loopback_port()?;
        let base_url = format!("http://127.0.0.1:{port}");
        let ping_url = format!("{base_url}/ping");

        let program = binary_path.to_string_lossy().into_owned();
        let mut cmd = new_background_command(&program);
        cmd.args(["server", "--host", "127.0.0.1", "--port", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Không khởi chạy được bgutil-pot: {e}"))?;

        let client = Client::builder()
            .connect_timeout(PING_TIMEOUT)
            .timeout(PING_TIMEOUT)
            .build()
            .map_err(|e| format!("Không khởi tạo được kết nối kiểm tra bgutil-pot: {e}"))?;

        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Err(format!(
                        "Tiến trình bgutil-pot đã tự thoát khi khởi động ({status})."
                    ));
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return Err(format!("Không theo dõi được tiến trình bgutil-pot: {e}"));
                }
            }

            if let Ok(resp) = client.get(&ping_url).send().await
                && resp.status().is_success()
            {
                return Ok(Self {
                    inner: Arc::new(PotServerInner {
                        base_url,
                        child: Mutex::new(Some(child)),
                    }),
                });
            }

            if Instant::now() >= deadline {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err("bgutil-pot khởi động quá thời gian chờ.".to_owned());
            }

            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    pub async fn shutdown(&self) {
        let mut guard = self.inner.child.lock().await;
        if let Some(mut child) = guard.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
    }
}

fn pick_free_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("Không tìm được cổng nội bộ trống cho bgutil-pot: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Không đọc được cổng nội bộ cho bgutil-pot: {e}"))?
        .port();
    Ok(port)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test]
    async fn pot_server_starts_polls_ping_and_shuts_down() {
        let dir = std::env::temp_dir().join(format!("smf-pot-srv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let script = dir.join("mock-bgutil-pot.sh");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env bash
set -euo pipefail
port=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "--port" ]]; then
    port="$2"
    shift 2
  else
    shift
  fi
done
exec python3 -c '
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/ping":
            body = b"{\"server_uptime\":1,\"version\":\"0.8.1\"}"
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()
    def log_message(self, *args): pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
' "$port"
"#,
        )
        .expect("write mock script");
        let mut perms = std::fs::metadata(&script).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");

        let handle = PotServerHandle::start(&script).await.expect("start mock pot server");
        let base_url = handle.base_url().to_owned();
        assert!(base_url.starts_with("http://127.0.0.1:"));

        let resp = reqwest::get(format!("{base_url}/ping"))
            .await
            .expect("ping running server");
        assert!(resp.status().is_success());

        handle.shutdown().await;
        let after = reqwest::Client::builder()
            .timeout(Duration::from_millis(300))
            .build()
            .expect("client")
            .get(format!("{base_url}/ping"))
            .send()
            .await;
        assert!(after.is_err(), "server must stop accepting connections after shutdown");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pot_server_reports_early_exit() {
        let dir = std::env::temp_dir().join(format!("smf-pot-exit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let script = dir.join("fail-pot.sh");
        std::fs::write(&script, "#!/usr/bin/env bash\nexit 1\n").expect("write script");
        let mut perms = std::fs::metadata(&script).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");

        let err = PotServerHandle::start(&script)
            .await
            .expect_err("expected early exit error");
        assert!(err.contains("bgutil-pot"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
