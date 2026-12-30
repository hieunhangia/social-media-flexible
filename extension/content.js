(() => {
  if (window.__FSDL_CONTENT_INSTALLED__) {
    return;
  }
  window.__FSDL_CONTENT_INSTALLED__ = true;

  const bootstrapExt = globalThis.browser ?? globalThis.chrome;
  if (!bootstrapExt?.runtime?.getURL) {
    return;
  }

  const MSG_SOURCE = "fsdl-page-hook";
  const READY_SOURCE = "fsdl-content-ready";
  const MAX_DRAWER_ITEMS = 25;
  const MIN_VIDEO_DIM = 180;
  const NAV_POLL_MS = 1500;
  const FEEDBACK_RESET_MS = 2000;

  const SHADOW_CSS = `
    :host {
      all: initial;
      position: fixed;
      right: 16px;
      bottom: 16px;
      z-index: 2147483646;
      font-family: system-ui, -apple-system, "Segoe UI", sans-serif;
      color: #f1f5f9;
      font-size: 13px;
      line-height: 1.4;
      pointer-events: none;
    }
    * {
      box-sizing: border-box;
    }
    .fsdl-wrap {
      display: flex;
      flex-direction: column;
      align-items: flex-end;
      gap: 8px;
      pointer-events: none;
    }
    .fsdl-pill {
      pointer-events: auto;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      padding: 8px 14px;
      border-radius: 999px;
      border: 1px solid rgba(148, 163, 184, 0.35);
      background: #0f172a;
      color: #f8fafc;
      font-size: 12px;
      font-weight: 700;
      cursor: pointer;
      box-shadow: 0 6px 20px rgba(0, 0, 0, 0.4);
    }
    .fsdl-pill:hover {
      background: #1e293b;
      border-color: #60a5fa;
    }
    .fsdl-drawer {
      pointer-events: auto;
      width: 320px;
      max-height: 440px;
      display: flex;
      flex-direction: column;
      background: #0f172a;
      border: 1px solid rgba(148, 163, 184, 0.3);
      border-radius: 12px;
      box-shadow: 0 12px 32px rgba(0, 0, 0, 0.5);
      overflow: hidden;
    }
    .fsdl-drawer.hidden {
      display: none;
    }
    .fsdl-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      padding: 10px 12px;
      background: #1e293b;
      border-bottom: 1px solid rgba(148, 163, 184, 0.2);
    }
    .fsdl-title {
      font-size: 13px;
      font-weight: 700;
      color: #f8fafc;
    }
    .fsdl-close {
      background: transparent;
      border: none;
      color: #94a3b8;
      font-size: 16px;
      cursor: pointer;
      padding: 0 4px;
      line-height: 1;
    }
    .fsdl-close:hover {
      color: #f8fafc;
    }
    .fsdl-actions {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
      padding: 8px 12px;
      border-bottom: 1px solid rgba(148, 163, 184, 0.2);
    }
    .fsdl-btn {
      padding: 5px 10px;
      border-radius: 6px;
      border: 1px solid rgba(148, 163, 184, 0.3);
      background: #1e293b;
      color: #f1f5f9;
      font-size: 11px;
      font-weight: 600;
      cursor: pointer;
    }
    .fsdl-btn:hover {
      background: #334155;
    }
    .fsdl-btn-primary {
      background: #2563eb;
      border-color: #3b82f6;
      color: #ffffff;
    }
    .fsdl-btn-primary:hover {
      background: #1d4ed8;
    }
    .fsdl-btn-ok {
      background: #16a34a;
      border-color: #22c55e;
      color: #ffffff;
    }
    .fsdl-btn-err {
      background: #dc2626;
      border-color: #ef4444;
      color: #ffffff;
    }
    .fsdl-list {
      overflow-y: auto;
      padding: 8px 10px;
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .fsdl-empty {
      color: #94a3b8;
      font-size: 12px;
      text-align: center;
      padding: 16px 8px;
    }
    .fsdl-item {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding: 7px 9px;
      border-radius: 8px;
      background: #1e293b;
      border: 1px solid rgba(148, 163, 184, 0.16);
    }
    .fsdl-item-meta {
      min-width: 0;
      flex: 1;
      display: flex;
      align-items: center;
      gap: 6px;
    }
    .fsdl-badge {
      flex-shrink: 0;
      font-size: 10px;
      font-weight: 700;
      padding: 2px 5px;
      border-radius: 4px;
      background: #334155;
      color: #e2e8f0;
    }
    .fsdl-badge-dash {
      background: #7c3aed;
      color: #ffffff;
    }
    .fsdl-badge-video {
      background: #0284c7;
      color: #ffffff;
    }
    .fsdl-badge-image {
      background: #0d9488;
      color: #ffffff;
    }
    .fsdl-label {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 12px;
      color: #e2e8f0;
    }
  `;

  function computeRouteKey(url) {
    try {
      const parsed = new URL(url);
      const idParts = [];
      for (const key of ["v", "fbid", "story_fbid"]) {
        const val = parsed.searchParams.get(key);
        if (val) {
          idParts.push(`${key}=${val}`);
        }
      }
      return `${parsed.origin}${parsed.pathname}${idParts.length ? `?${idParts.join("&")}` : ""}`;
    } catch {
      return String(url || "");
    }
  }

  function applyTempButtonFeedback(btn, ok, defaultText, useDataAttr = false) {
    const prevTimer = Number(btn.dataset.fsdlTimer || 0);
    if (prevTimer) {
      window.clearTimeout(prevTimer);
    }
    btn.textContent = ok ? "✓ Đã gửi" : "Lỗi";
    if (useDataAttr) {
      btn.setAttribute("data-fsdl-state", ok ? "ok" : "err");
    } else {
      btn.classList.remove("fsdl-btn-ok", "fsdl-btn-err");
      btn.classList.add(ok ? "fsdl-btn-ok" : "fsdl-btn-err");
    }
    const timer = window.setTimeout(() => {
      btn.textContent = defaultText;
      if (useDataAttr) {
        btn.removeAttribute("data-fsdl-state");
      } else {
        btn.classList.remove("fsdl-btn-ok", "fsdl-btn-err");
      }
      delete btn.dataset.fsdlTimer;
    }, FEEDBACK_RESET_MS);
    btn.dataset.fsdlTimer = String(timer);
  }

  (async () => {
    const [{ ext }, { detectPlatform, isHttpUrl }, parser] = await Promise.all([
      import(bootstrapExt.runtime.getURL("browser-api.js")),
      import(bootstrapExt.runtime.getURL("shared.js")),
      import(bootstrapExt.runtime.getURL("capture-parser.js")),
    ]);

    const {
      extractMediaFromJsonText,
      mergeCandidates,
      toDirectMediaItems,
      isCapturableImgCandidate,
    } = parser;

    let platform = detectPlatform(location.href);
    let captured = [];
    let lastUrl = location.href;
    let lastRouteKey = computeRouteKey(location.href);
    let drawerOpen = false;
    let hoveredMediaEl = null;
    let hoverRafPending = false;
    let pendingPoint = null;
    let hoverBusy = false;

    async function sendAction(payload) {
      try {
        const res = await ext.runtime.sendMessage(payload);
        return Boolean(res && res.ok);
      } catch {
        return false;
      }
    }

    function candidateBadgeInfo(c) {
      if (c.media_kind === "video" && c.audio_url) {
        return { text: "HD+AUDIO", cls: "fsdl-badge-dash" };
      }
      if (c.media_kind === "video") {
        return { text: "VIDEO", cls: "fsdl-badge-video" };
      }
      return { text: "IMAGE", cls: "fsdl-badge-image" };
    }

    // --- Shadow DOM Floating Launcher & Drawer ---
    const host = document.createElement("div");
    host.id = "fsdl-shadow-host";
    const shadow = host.attachShadow({ mode: "open" });

    const styleEl = document.createElement("style");
    styleEl.textContent = SHADOW_CSS;
    shadow.appendChild(styleEl);

    const wrap = document.createElement("div");
    wrap.className = "fsdl-wrap";

    const drawer = document.createElement("div");
    drawer.className = "fsdl-drawer hidden";

    const header = document.createElement("div");
    header.className = "fsdl-header";
    const titleEl = document.createElement("span");
    titleEl.className = "fsdl-title";
    titleEl.textContent = "flexible-social-dl";
    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "fsdl-close";
    closeBtn.textContent = "×";
    closeBtn.setAttribute("aria-label", "Đóng");
    header.append(titleEl, closeBtn);

    const actionsBar = document.createElement("div");
    actionsBar.className = "fsdl-actions";

    const downloadAllImagesBtn = document.createElement("button");
    downloadAllImagesBtn.type = "button";
    downloadAllImagesBtn.className = "fsdl-btn fsdl-btn-primary";
    downloadAllImagesBtn.style.display = "none";

    const downloadPageBtn = document.createElement("button");
    downloadPageBtn.type = "button";
    downloadPageBtn.className = "fsdl-btn";
    downloadPageBtn.textContent = "Tải trang (yt-dlp)";

    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "fsdl-btn";
    clearBtn.textContent = "Xóa DS";

    actionsBar.append(downloadAllImagesBtn, downloadPageBtn, clearBtn);

    const listEl = document.createElement("div");
    listEl.className = "fsdl-list";

    drawer.append(header, actionsBar, listEl);

    const pillBtn = document.createElement("button");
    pillBtn.type = "button";
    pillBtn.className = "fsdl-pill";
    pillBtn.textContent = "DL (0)";

    wrap.append(drawer, pillBtn);
    shadow.appendChild(wrap);
    document.documentElement.appendChild(host);

    function renderUi() {
      pillBtn.textContent = `DL (${captured.length})`;
      drawer.classList.toggle("hidden", !drawerOpen);

      const imageCandidates = captured.filter((c) => c.media_kind === "image");
      if (imageCandidates.length >= 2) {
        downloadAllImagesBtn.style.display = "";
        downloadAllImagesBtn.textContent = `Tải tất cả ảnh (${imageCandidates.length})`;
      } else {
        downloadAllImagesBtn.style.display = "none";
      }

      if (!drawerOpen) {
        return;
      }

      listEl.replaceChildren();
      if (captured.length === 0) {
        const empty = document.createElement("div");
        empty.className = "fsdl-empty";
        empty.textContent = "Chưa bắt được media nào. Cuộn hoặc phát media trên trang.";
        listEl.appendChild(empty);
        return;
      }

      const visible = captured.slice(-MAX_DRAWER_ITEMS).reverse();
      for (const candidate of visible) {
        const row = document.createElement("div");
        row.className = "fsdl-item";

        const meta = document.createElement("div");
        meta.className = "fsdl-item-meta";

        const badgeInfo = candidateBadgeInfo(candidate);
        const badge = document.createElement("span");
        badge.className = `fsdl-badge ${badgeInfo.cls}`;
        badge.textContent = badgeInfo.text;

        const label = document.createElement("span");
        label.className = "fsdl-label";
        const dimText =
          candidate.width > 0 && candidate.height > 0
            ? `${candidate.width}×${candidate.height}`
            : "";
        label.textContent = candidate.label || dimText || candidate.media_kind;

        meta.append(badge, label);

        const dlBtn = document.createElement("button");
        dlBtn.type = "button";
        dlBtn.className = "fsdl-btn fsdl-btn-primary";
        dlBtn.textContent = "Tải";
        dlBtn.addEventListener("click", async () => {
          dlBtn.textContent = "Đang gửi...";
          const items = toDirectMediaItems([candidate], location.href);
          const ok =
            items.length > 0 &&
            (await sendAction({
              action: "SUBMIT_DIRECT_MEDIA",
              sourceUrl: location.href,
              title: document.title,
              items,
            }));
          applyTempButtonFeedback(dlBtn, ok, "Tải");
        });

        row.append(meta, dlBtn);
        listEl.appendChild(row);
      }
    }

    pillBtn.addEventListener("click", () => {
      drawerOpen = !drawerOpen;
      renderUi();
    });

    closeBtn.addEventListener("click", () => {
      drawerOpen = false;
      renderUi();
    });

    downloadAllImagesBtn.addEventListener("click", async () => {
      const imageCandidates = captured.filter((c) => c.media_kind === "image");
      const defaultLabel = `Tải tất cả ảnh (${imageCandidates.length})`;
      if (imageCandidates.length === 0) {
        return;
      }
      downloadAllImagesBtn.textContent = "Đang gửi...";
      const items = toDirectMediaItems(imageCandidates, location.href);
      const ok =
        items.length > 0 &&
        (await sendAction({
          action: "SUBMIT_DIRECT_MEDIA",
          sourceUrl: location.href,
          title: document.title,
          items,
        }));
      applyTempButtonFeedback(downloadAllImagesBtn, ok, defaultLabel);
    });

    downloadPageBtn.addEventListener("click", async () => {
      downloadPageBtn.textContent = "Đang gửi...";
      const ok = await sendAction({
        action: "SUBMIT_TAB_URL",
        url: location.href,
        title: document.title,
        includeCookies: true,
      });
      applyTempButtonFeedback(downloadPageBtn, ok, "Tải trang (yt-dlp)");
    });

    clearBtn.addEventListener("click", () => {
      captured = [];
      renderUi();
    });

    // --- On-Media Hover Quick-Download Button ---
    const hoverBtn = document.createElement("button");
    hoverBtn.type = "button";
    hoverBtn.className = "fsdl-media-btn";
    hoverBtn.textContent = "Tải";
    hoverBtn.setAttribute("data-fsdl-hidden", "true");
    document.documentElement.appendChild(hoverBtn);

    function hideHoverBtn() {
      if (hoverBusy) {
        return;
      }
      hoveredMediaEl = null;
      hoverBtn.setAttribute("data-fsdl-hidden", "true");
    }

    function positionHoverBtn(el) {
      const rect = el.getBoundingClientRect();
      if (
        rect.width <= 0 ||
        rect.height <= 0 ||
        rect.bottom < 0 ||
        rect.right < 0 ||
        rect.top > window.innerHeight ||
        rect.left > window.innerWidth
      ) {
        hideHoverBtn();
        return;
      }
      const btnWidth = 72;
      const top = Math.max(8, Math.min(window.innerHeight - 36, rect.top + 8));
      const left = Math.max(8, Math.min(window.innerWidth - btnWidth - 8, rect.right - btnWidth - 8));
      hoverBtn.style.top = `${Math.round(top)}px`;
      hoverBtn.style.left = `${Math.round(left)}px`;
      hoverBtn.removeAttribute("data-fsdl-hidden");
    }

    function isEligibleMediaElement(el) {
      if (!el || typeof el.tagName !== "string") {
        return false;
      }
      const tag = el.tagName.toUpperCase();
      if (tag === "IMG") {
        return isCapturableImgCandidate({
          src: el.currentSrc || el.src,
          naturalWidth: el.naturalWidth,
          naturalHeight: el.naturalHeight,
        });
      }
      if (tag === "VIDEO") {
        const rect = el.getBoundingClientRect();
        return rect.width >= MIN_VIDEO_DIM && rect.height >= MIN_VIDEO_DIM;
      }
      return false;
    }

    function findMediaAtPoint(x, y) {
      if (typeof document.elementsFromPoint !== "function") {
        return null;
      }
      const stack = document.elementsFromPoint(x, y);
      for (const node of stack) {
        if (node === hoverBtn) {
          return hoveredMediaEl;
        }
        if (node === host) {
          return null;
        }
        if (isEligibleMediaElement(node)) {
          return node;
        }
      }
      return null;
    }

    function pickBestVideoCandidate() {
      let best = null;
      for (let i = captured.length - 1; i >= 0; i -= 1) {
        const c = captured[i];
        if (c.media_kind !== "video" || !isHttpUrl(c.url)) {
          continue;
        }
        if (!best || (c.qualityScore || 0) > (best.qualityScore || 0)) {
          best = c;
        }
      }
      return best;
    }

    function findMatchingCapturedImage(imgSrc) {
      try {
        const targetPath = new URL(imgSrc).pathname;
        const targetFile = targetPath.split("/").pop() || "";
        if (!targetFile) {
          return null;
        }
        let best = null;
        for (const c of captured) {
          if (c.media_kind !== "image" || !isHttpUrl(c.url)) {
            continue;
          }
          const cPath = new URL(c.url).pathname;
          if (cPath === targetPath || c.url === imgSrc) {
            if (!best || (c.qualityScore || 0) > (best.qualityScore || 0)) {
              best = c;
            }
          }
        }
        return best;
      } catch {
        return null;
      }
    }

    hoverBtn.addEventListener("click", async (event) => {
      event.preventDefault();
      event.stopPropagation();
      const target = hoveredMediaEl;
      if (!target) {
        return;
      }

      hoverBusy = true;
      hoverBtn.textContent = "Đang gửi...";
      let ok = false;

      const tag = target.tagName.toUpperCase();
      if (tag === "IMG") {
        const imgSrc = target.currentSrc || target.src || "";
        const matched = findMatchingCapturedImage(imgSrc);
        const candidate = matched || {
          media_kind: "image",
          url: imgSrc,
          audio_url: null,
          filename_hint: null,
          headers: { Referer: location.href },
        };
        const items = toDirectMediaItems([candidate], location.href);
        if (items.length > 0) {
          ok = await sendAction({
            action: "SUBMIT_DIRECT_MEDIA",
            sourceUrl: location.href,
            title: document.title,
            items,
          });
        }
      } else if (tag === "VIDEO") {
        const vSrc = target.currentSrc || target.src || "";
        if (isHttpUrl(vSrc)) {
          const items = toDirectMediaItems(
            [
              {
                media_kind: "video",
                url: vSrc,
                audio_url: null,
                filename_hint: null,
                headers: { Referer: location.href },
              },
            ],
            location.href,
          );
          if (items.length > 0) {
            ok = await sendAction({
              action: "SUBMIT_DIRECT_MEDIA",
              sourceUrl: location.href,
              title: document.title,
              items,
            });
          }
        } else {
          const bestVideo = pickBestVideoCandidate();
          if (bestVideo) {
            const items = toDirectMediaItems([bestVideo], location.href);
            ok =
              items.length > 0 &&
              (await sendAction({
                action: "SUBMIT_DIRECT_MEDIA",
                sourceUrl: location.href,
                title: document.title,
                items,
              }));
          } else {
            ok = await sendAction({
              action: "SUBMIT_TAB_URL",
              url: location.href,
              title: document.title,
              includeCookies: true,
            });
          }
        }
      }

      hoverBusy = false;
      applyTempButtonFeedback(hoverBtn, ok, "Tải", true);
    });

    document.addEventListener(
      "mousemove",
      (event) => {
        if (hoverBusy) {
          return;
        }
        pendingPoint = { x: event.clientX, y: event.clientY, target: event.target };
        if (hoverRafPending) {
          return;
        }
        hoverRafPending = true;
        window.requestAnimationFrame(() => {
          hoverRafPending = false;
          const pt = pendingPoint;
          if (!pt || hoverBusy) {
            return;
          }
          if (pt.target === hoverBtn && hoveredMediaEl) {
            positionHoverBtn(hoveredMediaEl);
            return;
          }
          const found = isEligibleMediaElement(pt.target)
            ? pt.target
            : findMediaAtPoint(pt.x, pt.y);
          if (found) {
            hoveredMediaEl = found;
            positionHoverBtn(found);
          } else {
            hideHoverBtn();
          }
        });
      },
      { passive: true },
    );

    window.addEventListener(
      "scroll",
      () => {
        if (hoveredMediaEl && !hoverBusy) {
          positionHoverBtn(hoveredMediaEl);
        }
      },
      { passive: true, capture: true },
    );

    // --- Hook Payload Listener ---
    window.addEventListener("message", (event) => {
      if (event.source !== window || event.data?.source !== MSG_SOURCE) {
        return;
      }
      if (typeof event.data.text !== "string") {
        return;
      }
      const extracted = extractMediaFromJsonText(platform, event.data.text, location.href);
      if (extracted.length > 0) {
        captured = mergeCandidates(captured, extracted);
        renderUi();
      }
    });
    window.postMessage({ source: READY_SOURCE }, window.location.origin);

    // --- SPA Navigation Handling ---
    function checkNavigation() {
      if (location.href === lastUrl) {
        return;
      }
      lastUrl = location.href;
      platform = detectPlatform(location.href);
      const nextRoute = computeRouteKey(location.href);
      if (nextRoute !== lastRouteKey) {
        lastRouteKey = nextRoute;
        captured = [];
        hideHoverBtn();
        renderUi();
      }
    }

    window.addEventListener("popstate", checkNavigation);
    window.setInterval(checkNavigation, NAV_POLL_MS);

    // --- Runtime Message Hook ---
    ext.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
      if (msg && msg.action === "GET_CAPTURED_MEDIA") {
        sendResponse({ ok: true, count: captured.length, platform });
      }
    });

    renderUi();
  })().catch(() => {
    // Gracefully fail without disrupting host page.
  });
})();
