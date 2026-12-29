const statusEl = document.getElementById("server-status");

async function checkHealth() {
  try {
    const res = await fetch("/api/health");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const data = await res.json();
    statusEl.textContent = data.status === "ok" ? "Server Online" : "Unknown";
    statusEl.className = "badge ok";
  } catch {
    statusEl.textContent = "Server Offline";
    statusEl.className = "badge err";
  }
}

checkHealth();
