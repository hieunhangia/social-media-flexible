(() => {
  if (window.__SMF_CONTENT_INSTALLED__) {
    return;
  }
  window.__SMF_CONTENT_INSTALLED__ = true;

  const bootstrapExt = globalThis.browser ?? globalThis.chrome;
  if (!bootstrapExt?.runtime?.getURL) {
    return;
  }

  const MSG_SOURCE = "smf-page-hook";
  const READY_SOURCE = "smf-content-ready";
  const MAX_VISIBLE_ITEMS = 30;
  const MIN_VIDEO_WIDTH = 180;
  const MIN_VIDEO_HEIGHT = 120;
  const NAV_POLL_MS = 1200;

  const SHADOW_CSS = `
    :host {
      all: initial;
      font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
      color: #f1f5f9;
      font-size: 13px;
      line-height: 1.4;
      pointer-events: none;
    }
    * {
      box-sizing: border-box;
    }
    .hidden {
      display: none !important;
    }

    /* IDM-style Floating Video Player Bar */
    .smf-video-bar-wrap {
      position: fixed;
      z-index: 2147483647;
      display: flex;
      flex-direction: column;
      align-items: flex-end;
      gap: 6px;
      pointer-events: none;
    }
    .smf-video-bar {
      pointer-events: auto;
      display: inline-flex;
      align-items: stretch;
      border-radius: 8px;
      overflow: hidden;
      background: rgba(15, 23, 42, 0.94);
      border: 1px solid rgba(59, 130, 246, 0.6);
      box-shadow: 0 6px 20px rgba(0, 0, 0, 0.45);
      backdrop-filter: blur(8px);
    }
    .smf-video-bar-btn {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      border: none;
      background: transparent;
      color: #f8fafc;
      font-size: 12px;
      font-weight: 650;
      padding: 7px 11px;
      cursor: pointer;
      white-space: nowrap;
    }
    .smf-video-bar-btn:hover {
      background: rgba(37, 99, 235, 0.9);
    }
    .smf-video-bar-btn.smf-yt {
      background: rgba(220, 38, 38, 0.16);
    }
    .smf-video-bar-btn.smf-yt:hover {
      background: rgba(220, 38, 38, 0.85);
    }
    .smf-video-bar-copy {
      border: none;
      border-left: 1px solid rgba(148, 163, 184, 0.25);
      background: transparent;
      color: #e2e8f0;
      font-size: 11px;
      font-weight: 600;
      padding: 0 9px;
      cursor: pointer;
      white-space: nowrap;
    }
    .smf-video-bar-copy:hover {
      background: rgba(16, 185, 129, 0.8);
      color: #ffffff;
    }
    .smf-video-bar-dismiss {
      border: none;
      border-left: 1px solid rgba(148, 163, 184, 0.25);
      background: transparent;
      color: #94a3b8;
      font-size: 14px;
      padding: 0 8px;
      cursor: pointer;
      line-height: 1;
    }
    .smf-video-bar-dismiss:hover {
      color: #f8fafc;
      background: rgba(148, 163, 184, 0.18);
    }
    .smf-video-menu {
      pointer-events: auto;
      width: 320px;
      max-height: 300px;
      overflow-y: auto;
      background: rgba(15, 23, 42, 0.96);
      border: 1px solid rgba(148, 163, 184, 0.35);
      border-radius: 10px;
      padding: 6px;
      box-shadow: 0 12px 30px rgba(0, 0, 0, 0.55);
      display: flex;
      flex-direction: column;
      gap: 4px;
    }
    .smf-menu-row {
      display: flex;
      flex-direction: column;
      align-items: stretch;
      gap: 5px;
      border: 1px solid rgba(148, 163, 184, 0.16);
      border-radius: 8px;
      background: #1e293b;
      padding: 7px 9px;
    }
    .smf-menu-info {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      min-width: 0;
      font-size: 12px;
      color: #f1f5f9;
    }
    .smf-menu-left {
      min-width: 0;
      flex: 1;
      display: flex;
      align-items: center;
      gap: 6px;
    }
    .smf-menu-text {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-weight: 550;
    }
    .smf-menu-right {
      flex-shrink: 0;
      font-size: 11px;
      color: #cbd5e1;
      font-variant-numeric: tabular-nums;
    }

    /* Bottom-Right Compact Pill & Drawer */
    .smf-corner-wrap {
      position: fixed;
      right: 16px;
      bottom: 16px;
      z-index: 2147483646;
      display: flex;
      flex-direction: column;
      align-items: flex-end;
      gap: 8px;
      pointer-events: none;
    }
    .smf-pill-group {
      pointer-events: auto;
      display: inline-flex;
      align-items: stretch;
      border-radius: 999px;
      overflow: hidden;
      border: 1px solid rgba(59, 130, 246, 0.55);
      background: rgba(15, 23, 42, 0.94);
      box-shadow: 0 6px 20px rgba(0, 0, 0, 0.45);
    }
    .smf-pill {
      pointer-events: auto;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      padding: 8px 13px;
      border: none;
      background: transparent;
      color: #f8fafc;
      font-size: 12px;
      font-weight: 700;
      cursor: pointer;
    }
    .smf-pill:hover {
      background: rgba(37, 99, 235, 0.85);
    }
    .smf-pill-copy {
      pointer-events: auto;
      border: none;
      border-left: 1px solid rgba(148, 163, 184, 0.28);
      background: transparent;
      color: #e2e8f0;
      font-size: 11px;
      font-weight: 650;
      padding: 0 10px;
      cursor: pointer;
      white-space: nowrap;
    }
    .smf-pill-copy:hover {
      background: rgba(16, 185, 129, 0.8);
      color: #ffffff;
    }
    .smf-pill-toggle {
      pointer-events: auto;
      border: none;
      border-left: 1px solid rgba(148, 163, 184, 0.28);
      background: transparent;
      color: #cbd5e1;
      font-size: 12px;
      padding: 0 10px;
      cursor: pointer;
    }
    .smf-pill-toggle:hover {
      background: #1e293b;
      color: #f8fafc;
    }
    .smf-drawer {
      pointer-events: auto;
      width: 340px;
      max-height: 440px;
      display: flex;
      flex-direction: column;
      background: #0f172a;
      border: 1px solid rgba(148, 163, 184, 0.3);
      border-radius: 12px;
      box-shadow: 0 12px 32px rgba(0, 0, 0, 0.5);
      overflow: hidden;
    }
    .smf-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      padding: 10px 12px;
      background: #1e293b;
      border-bottom: 1px solid rgba(148, 163, 184, 0.2);
    }
    .smf-title {
      font-size: 13px;
      font-weight: 700;
      color: #f8fafc;
    }
    .smf-close {
      background: transparent;
      border: none;
      color: #94a3b8;
      font-size: 16px;
      cursor: pointer;
      padding: 0 4px;
      line-height: 1;
    }
    .smf-close:hover {
      color: #f8fafc;
    }
    .smf-actions {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
      padding: 8px 12px;
      border-bottom: 1px solid rgba(148, 163, 184, 0.2);
    }
    .smf-btn {
      padding: 5px 10px;
      border-radius: 6px;
      border: 1px solid rgba(148, 163, 184, 0.3);
      background: #1e293b;
      color: #f1f5f9;
      font-size: 11px;
      font-weight: 600;
      cursor: pointer;
      white-space: nowrap;
    }
    .smf-btn:hover {
      background: #334155;
    }
    .smf-btn-block {
      width: 100%;
      text-align: center;
    }
    .smf-btn-primary {
      background: #2563eb;
      border-color: #3b82f6;
      color: #ffffff;
    }
    .smf-btn-primary:hover {
      background: #1d4ed8;
    }
    .smf-list {
      overflow-y: auto;
      padding: 8px 10px;
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .smf-item {
      display: flex;
      flex-direction: column;
      align-items: stretch;
      gap: 6px;
      padding: 8px 9px;
      border-radius: 8px;
      background: #1e293b;
      border: 1px solid rgba(148, 163, 184, 0.16);
    }
    .smf-item-meta {
      min-width: 0;
      flex: 1;
      display: flex;
      flex-direction: column;
      gap: 2px;
    }
    .smf-item-top {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
    }
    .smf-item-sub {
      font-size: 10px;
      color: #94a3b8;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .smf-badge {
      flex-shrink: 0;
      font-size: 10px;
      font-weight: 700;
      padding: 1px 5px;
      border-radius: 4px;
      background: #334155;
      color: #e2e8f0;
    }
    .smf-badge-hls {
      background: #d97706;
      color: #ffffff;
    }
    .smf-badge-dash {
      background: #7c3aed;
      color: #ffffff;
    }
    .smf-badge-video {
      background: #0284c7;
      color: #ffffff;
    }
    .smf-badge-audio {
      background: #059669;
      color: #ffffff;
    }
    .smf-badge-image {
      background: #0d9488;
      color: #ffffff;
    }
    .smf-label {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 12px;
      color: #e2e8f0;
    }
  `;

  function badgeInfoForCandidate(c) {
    if (c.stream_type === "hls" || (c.delivery === "manifest_ffmpeg" && /\.m3u8(\?|$)/i.test(c.url || ""))) {
      return { text: "HLS", cls: "smf-badge-hls" };
    }
    if (c.stream_type === "dash" || (c.delivery === "manifest_ffmpeg" && /\.mpd(\?|$)/i.test(c.url || ""))) {
      return { text: "DASH", cls: "smf-badge-dash" };
    }
    if (c.media_kind === "video" && c.audio_url) {
      return { text: "HD+AUDIO", cls: "smf-badge-dash" };
    }
    if (c.media_kind === "video") {
      return { text: "VIDEO", cls: "smf-badge-video" };
    }
    if (c.media_kind === "audio") {
      return { text: "AUDIO", cls: "smf-badge-audio" };
    }
    return { text: "IMAGE", cls: "smf-badge-image" };
  }

  function safeHost(url) {
    try {
      return new URL(url).hostname;
    } catch {
      return "";
    }
  }

  (async () => {
    const [{ ext }, shared, parser, sniffer] = await Promise.all([
      import(bootstrapExt.runtime.getURL("browser-api.js")),
      import(bootstrapExt.runtime.getURL("shared.js")),
      import(bootstrapExt.runtime.getURL("capture-parser.js")),
      import(bootstrapExt.runtime.getURL("media-sniffer.js")),
    ]);

    const {
      buildCaptureRedirectUrl,
      buildDesktopCaptureCode,
      computeRouteKey,
      copyTextToClipboard,
      detectPlatform,
      formatBytesCompact,
      isHttpUrl,
      isOwnAppUrl,
      isYoutubeUrl,
    } = shared;

    if (isOwnAppUrl(location.href)) {
      return;
    }

    const { extractMediaFromJsonText, isCapturableImgCandidate } = parser;
    const { mergeMediaCandidates } = sniffer;

    let platform = detectPlatform(location.href);
    let captured = [];
    let youtubeDetected = isYoutubeUrl(location.href);
    let lastUrl = location.href;
    let lastRouteKey = computeRouteKey(location.href);
    let drawerOpen = false;
    let videoMenuOpen = false;
    let videoBarDismissed = false;
    let activeVideoEl = null;
    let hoveredImgEl = null;
    let hoverRafPending = false;
    let pendingPoint = null;

    const copyTimers = new WeakMap();

    function flashCopied(btn, copiedLabel = "Đã chép ✓") {
      if (!btn) {
        return;
      }
      if (!btn.dataset.smfOrigLabel) {
        btn.dataset.smfOrigLabel = btn.textContent;
      }
      btn.textContent = copiedLabel;
      const prev = copyTimers.get(btn);
      if (prev) {
        clearTimeout(prev);
      }
      const timer = window.setTimeout(() => {
        btn.textContent = btn.dataset.smfOrigLabel || btn.textContent;
        delete btn.dataset.smfOrigLabel;
        copyTimers.delete(btn);
      }, 1800);
      copyTimers.set(btn, timer);
    }

    async function copyCaptureCode(
      { sourceUrl = location.href, title = document.title, items = [] } = {},
      triggerBtn = null,
    ) {
      let code;
      try {
        code = buildDesktopCaptureCode({ sourceUrl, title, items });
      } catch {
        return;
      }
      const ok = await copyTextToClipboard(code);
      flashCopied(triggerBtn, ok ? "Đã chép ✓" : "Lỗi chép");
    }

    async function openCapture({ sourceUrl = location.href, title = document.title, items = [] } = {}) {
      let redirectUrl;
      try {
        redirectUrl = buildCaptureRedirectUrl({ sourceUrl, title, items });
      } catch {
        return;
      }
      try {
        const res = await ext.runtime.sendMessage({
          action: "OPEN_CAPTURE_URL",
          url: redirectUrl,
        });
        if (res?.ok) {
          return;
        }
      } catch {
        // Fallback if service worker is waking or extension reloaded.
      }
      window.open(redirectUrl, "_blank", "noopener,noreferrer");
    }

    function reportPageMedia(newItems) {
      if (!Array.isArray(newItems) || newItems.length === 0) {
        return;
      }
      captured = mergeMediaCandidates(captured, newItems);
      renderCornerUi();
      renderVideoBar();
      void ext.runtime
        .sendMessage({ action: "REPORT_PAGE_MEDIA", items: newItems })
        .catch(() => {});
    }

    // --- Shadow DOM Host ---
    const host = document.createElement("div");
    host.id = "smf-shadow-host";
    const shadow = host.attachShadow({ mode: "open" });

    const styleEl = document.createElement("style");
    styleEl.textContent = SHADOW_CSS;
    shadow.appendChild(styleEl);

    // 1. IDM-Style Video Player Floating Bar
    const videoBarWrap = document.createElement("div");
    videoBarWrap.className = "smf-video-bar-wrap hidden";

    const videoBar = document.createElement("div");
    videoBar.className = "smf-video-bar";

    const videoBarBtn = document.createElement("button");
    videoBarBtn.type = "button";
    videoBarBtn.className = "smf-video-bar-btn";

    const videoBarCopyBtn = document.createElement("button");
    videoBarCopyBtn.type = "button";
    videoBarCopyBtn.className = "smf-video-bar-copy hidden";
    videoBarCopyBtn.textContent = "Copy mã để tải tại app trên máy";
    videoBarCopyBtn.title = "Sao chép mã đã encode để dán vào app trên máy";

    const videoBarDismiss = document.createElement("button");
    videoBarDismiss.type = "button";
    videoBarDismiss.className = "smf-video-bar-dismiss";
    videoBarDismiss.textContent = "×";
    videoBarDismiss.setAttribute("aria-label", "Ẩn thanh tải video");

    videoBar.append(videoBarBtn, videoBarCopyBtn, videoBarDismiss);

    const videoMenu = document.createElement("div");
    videoMenu.className = "smf-video-menu hidden";

    videoBarWrap.append(videoBar, videoMenu);

    // 2. Bottom-Right Compact Media Pill & Drawer
    const cornerWrap = document.createElement("div");
    cornerWrap.className = "smf-corner-wrap hidden";

    const drawer = document.createElement("div");
    drawer.className = "smf-drawer hidden";

    const header = document.createElement("div");
    header.className = "smf-header";
    const titleEl = document.createElement("span");
    titleEl.className = "smf-title";
    titleEl.textContent = "social-media-flexible";
    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "smf-close";
    closeBtn.textContent = "×";
    closeBtn.setAttribute("aria-label", "Đóng");
    header.append(titleEl, closeBtn);

    const actionsBar = document.createElement("div");
    actionsBar.className = "smf-actions";

    const openAllImagesBtn = document.createElement("button");
    openAllImagesBtn.type = "button";
    openAllImagesBtn.className = "smf-btn smf-btn-primary hidden";

    const copyAllImagesBtn = document.createElement("button");
    copyAllImagesBtn.type = "button";
    copyAllImagesBtn.className = "smf-btn hidden";
    copyAllImagesBtn.textContent = "Copy mã tất cả ảnh";
    copyAllImagesBtn.title = "Sao chép mã tất cả ảnh để dán vào app trên máy";

    const copyPageBtn = document.createElement("button");
    copyPageBtn.type = "button";
    copyPageBtn.className = "smf-btn smf-btn-block";
    copyPageBtn.textContent = "Copy mã để tải tại app trên máy";
    copyPageBtn.title = "Sao chép mã đã encode để dán vào app trên máy";

    const openPageBtn = document.createElement("button");
    openPageBtn.type = "button";
    openPageBtn.className = "smf-btn smf-btn-primary smf-btn-block";
    openPageBtn.textContent = "Tải ngay trên web";

    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "smf-btn";
    clearBtn.textContent = "Xóa DS";

    actionsBar.append(copyPageBtn, openPageBtn, openAllImagesBtn, copyAllImagesBtn, clearBtn);

    const listEl = document.createElement("div");
    listEl.className = "smf-list";

    drawer.append(header, actionsBar, listEl);

    const pillGroup = document.createElement("div");
    pillGroup.className = "smf-pill-group";

    const pillBtn = document.createElement("button");
    pillBtn.type = "button";
    pillBtn.className = "smf-pill";

    const pillCopyBtn = document.createElement("button");
    pillCopyBtn.type = "button";
    pillCopyBtn.className = "smf-pill-copy hidden";
    pillCopyBtn.textContent = "Copy mã để tải tại app trên máy";
    pillCopyBtn.title = "Sao chép mã đã encode để dán vào app trên máy";

    const pillToggleBtn = document.createElement("button");
    pillToggleBtn.type = "button";
    pillToggleBtn.className = "smf-pill-toggle";
    pillToggleBtn.textContent = "▾";
    pillToggleBtn.setAttribute("aria-label", "Mở danh sách media");

    pillGroup.append(pillBtn, pillCopyBtn, pillToggleBtn);
    cornerWrap.append(drawer, pillGroup);

    shadow.append(videoBarWrap, cornerWrap);
    document.documentElement.appendChild(host);

    // --- On-Image Hover Button (Social platforms only) ---
    const imgHoverBtn = document.createElement("button");
    imgHoverBtn.type = "button";
    imgHoverBtn.className = "smf-media-btn";
    imgHoverBtn.textContent = "Tải ↗";
    imgHoverBtn.setAttribute("data-smf-hidden", "true");
    document.documentElement.appendChild(imgHoverBtn);

    function getStreamableItems() {
      return captured.filter((c) => c.media_kind === "video" || c.media_kind === "audio");
    }

    function hideImgHoverBtn() {
      hoveredImgEl = null;
      imgHoverBtn.setAttribute("data-smf-hidden", "true");
    }

    function positionImgHoverBtn(el) {
      const rect = el.getBoundingClientRect();
      if (
        rect.width <= 0 ||
        rect.height <= 0 ||
        rect.bottom < 0 ||
        rect.right < 0 ||
        rect.top > window.innerHeight ||
        rect.left > window.innerWidth
      ) {
        hideImgHoverBtn();
        return;
      }
      const btnWidth = 68;
      const top = Math.max(8, Math.min(window.innerHeight - 36, rect.top + 8));
      const left = Math.max(8, Math.min(window.innerWidth - btnWidth - 8, rect.right - btnWidth - 8));
      imgHoverBtn.style.top = `${Math.round(top)}px`;
      imgHoverBtn.style.left = `${Math.round(left)}px`;
      imgHoverBtn.removeAttribute("data-smf-hidden");
    }

    function findMatchingCapturedImage(imgSrc) {
      try {
        const targetPath = new URL(imgSrc).pathname;
        let best = null;
        for (const c of captured) {
          if (c.media_kind !== "image" || !isHttpUrl(c.url)) {
            continue;
          }
          if (c.url === imgSrc || new URL(c.url).pathname === targetPath) {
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

    function positionVideoBar() {
      if (!activeVideoEl || !document.contains(activeVideoEl)) {
        videoBarWrap.classList.add("hidden");
        return false;
      }
      const rect = activeVideoEl.getBoundingClientRect();
      if (
        rect.width < MIN_VIDEO_WIDTH ||
        rect.height < MIN_VIDEO_HEIGHT ||
        rect.bottom < 20 ||
        rect.right < 40 ||
        rect.top > window.innerHeight - 20 ||
        rect.left > window.innerWidth - 40
      ) {
        videoBarWrap.classList.add("hidden");
        return false;
      }
      const top = Math.max(8, Math.min(window.innerHeight - 44, rect.top + 8));
      const right = Math.max(8, Math.min(window.innerWidth - 160, window.innerWidth - rect.right + 8));
      videoBarWrap.style.top = `${Math.round(top)}px`;
      videoBarWrap.style.right = `${Math.round(right)}px`;
      return true;
    }

    function renderVideoBar() {
      if (videoBarDismissed || !activeVideoEl) {
        videoBarWrap.classList.add("hidden");
        videoMenu.classList.add("hidden");
        videoMenuOpen = false;
        return;
      }

      const streams = getStreamableItems();
      const vSrc = activeVideoEl.currentSrc || activeVideoEl.src || "";
      const hasDirectVideoSrc = isHttpUrl(vSrc);
      const isYt = youtubeDetected || isYoutubeUrl(location.href);

      if (streams.length === 0 && !isYt && !hasDirectVideoSrc) {
        videoBarWrap.classList.add("hidden");
        return;
      }

      if (!positionVideoBar()) {
        return;
      }

      videoBarWrap.classList.remove("hidden");
      videoBarBtn.classList.toggle("smf-yt", isYt && streams.length === 0);

      if (isYt && streams.length === 0) {
        videoBarBtn.textContent = "Tải ngay trên web";
        videoBarCopyBtn.classList.remove("hidden");
        videoMenu.classList.add("hidden");
        videoMenuOpen = false;
        return;
      }

      if (streams.length === 1) {
        const only = streams[0];
        const sizeText = formatBytesCompact(only.size_bytes);
        const badge = badgeInfoForCandidate(only).text;
        const meta = sizeText ? `${badge} · ${sizeText}` : badge;
        videoBarBtn.textContent = `Tải ngay trên web · ${meta}`;
        videoBarCopyBtn.classList.remove("hidden");
        videoMenu.classList.add("hidden");
        videoMenuOpen = false;
        return;
      }

      if (streams.length === 0 && hasDirectVideoSrc) {
        videoBarBtn.textContent = "Tải ngay trên web";
        videoBarCopyBtn.classList.remove("hidden");
        videoMenu.classList.add("hidden");
        videoMenuOpen = false;
        return;
      }

      videoBarBtn.textContent = `⬇ Tải video này (${streams.length}) ▾`;
      videoBarCopyBtn.classList.add("hidden");
      videoMenu.classList.toggle("hidden", !videoMenuOpen);
      if (!videoMenuOpen) {
        return;
      }

      videoMenu.replaceChildren();
      for (const item of streams.slice(0, MAX_VISIBLE_ITEMS)) {
        const menuRow = document.createElement("div");
        menuRow.className = "smf-menu-row";

        const infoRow = document.createElement("div");
        infoRow.className = "smf-menu-info";

        const left = document.createElement("span");
        left.className = "smf-menu-left";
        const badgeInfo = badgeInfoForCandidate(item);
        const badge = document.createElement("span");
        badge.className = `smf-badge ${badgeInfo.cls}`;
        badge.textContent = badgeInfo.text;
        const label = document.createElement("span");
        label.className = "smf-menu-text";
        label.textContent = item.label || safeHost(item.url) || item.media_kind;
        left.append(badge, label);

        const right = document.createElement("span");
        right.className = "smf-menu-right";
        const sizeText = formatBytesCompact(item.size_bytes);
        right.textContent = sizeText || "";
        infoRow.append(left, right);

        const rowCopyBtn = document.createElement("button");
        rowCopyBtn.type = "button";
        rowCopyBtn.className = "smf-btn smf-btn-block";
        rowCopyBtn.textContent = "Copy mã để tải tại app trên máy";
        rowCopyBtn.title = "Sao chép mã đã encode để dán vào app trên máy";
        rowCopyBtn.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          void copyCaptureCode({ items: [item] }, rowCopyBtn);
        });

        const rowBtn = document.createElement("button");
        rowBtn.type = "button";
        rowBtn.className = "smf-btn smf-btn-primary smf-btn-block";
        rowBtn.textContent = "Tải ngay trên web";
        rowBtn.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          videoMenuOpen = false;
          renderVideoBar();
          void openCapture({ items: [item] });
        });

        menuRow.append(infoRow, rowCopyBtn, rowBtn);
        videoMenu.appendChild(menuRow);
      }

      const fallbackRow = document.createElement("div");
      fallbackRow.className = "smf-menu-row";

      const fallbackInfo = document.createElement("div");
      fallbackInfo.className = "smf-menu-info";
      fallbackInfo.textContent = "Trang hiện tại (yt-dlp / gallery-dl)";

      const fallbackCopyBtn = document.createElement("button");
      fallbackCopyBtn.type = "button";
      fallbackCopyBtn.className = "smf-btn smf-btn-block";
      fallbackCopyBtn.textContent = "Copy mã để tải tại app trên máy";
      fallbackCopyBtn.title = "Sao chép mã đã encode để dán vào app trên máy";
      fallbackCopyBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        void copyCaptureCode({ items: [] }, fallbackCopyBtn);
      });

      const fallbackBtn = document.createElement("button");
      fallbackBtn.type = "button";
      fallbackBtn.className = "smf-btn smf-btn-primary smf-btn-block";
      fallbackBtn.textContent = "Tải ngay trên web";
      fallbackBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        videoMenuOpen = false;
        renderVideoBar();
        void openCapture({ items: [] });
      });

      fallbackRow.append(fallbackInfo, fallbackCopyBtn, fallbackBtn);
      videoMenu.appendChild(fallbackRow);
    }

    function renderCornerUi() {
      const hasContent = captured.length > 0 || youtubeDetected;
      cornerWrap.classList.toggle("hidden", !hasContent);
      if (!hasContent) {
        drawerOpen = false;
        drawer.classList.add("hidden");
        return;
      }

      if (captured.length === 0 && youtubeDetected) {
        pillBtn.textContent = "Tải ngay trên web";
        pillCopyBtn.classList.remove("hidden");
        pillToggleBtn.classList.add("hidden");
        drawerOpen = false;
        drawer.classList.add("hidden");
        return;
      }

      if (captured.length === 1) {
        const only = captured[0];
        const sizeText = formatBytesCompact(only.size_bytes);
        pillBtn.textContent = sizeText ? `Tải ngay trên web · ${sizeText}` : "Tải ngay trên web";
        pillCopyBtn.classList.remove("hidden");
        pillToggleBtn.classList.remove("hidden");
      } else {
        pillBtn.textContent = `Bắt được ${captured.length} media`;
        pillCopyBtn.classList.add("hidden");
        pillToggleBtn.classList.add("hidden");
      }

      drawer.classList.toggle("hidden", !drawerOpen);

      const imageCandidates = captured.filter((c) => c.media_kind === "image");
      if (imageCandidates.length >= 2) {
        openAllImagesBtn.classList.remove("hidden");
        openAllImagesBtn.textContent = `Tất cả ảnh (${imageCandidates.length})`;
        copyAllImagesBtn.classList.remove("hidden");
      } else {
        openAllImagesBtn.classList.add("hidden");
        copyAllImagesBtn.classList.add("hidden");
      }

      if (!drawerOpen) {
        return;
      }

      listEl.replaceChildren();
      for (const candidate of captured.slice(0, MAX_VISIBLE_ITEMS)) {
        const row = document.createElement("div");
        row.className = "smf-item";

        const meta = document.createElement("div");
        meta.className = "smf-item-meta";

        const top = document.createElement("div");
        top.className = "smf-item-top";
        const badgeInfo = badgeInfoForCandidate(candidate);
        const badge = document.createElement("span");
        badge.className = `smf-badge ${badgeInfo.cls}`;
        badge.textContent = badgeInfo.text;
        const label = document.createElement("span");
        label.className = "smf-label";
        label.textContent = candidate.label || candidate.media_kind;
        top.append(badge, label);

        const sub = document.createElement("div");
        sub.className = "smf-item-sub";
        const parts = [];
        const sizeText = formatBytesCompact(candidate.size_bytes);
        if (sizeText) parts.push(sizeText);
        if (candidate.width > 0 && candidate.height > 0) {
          parts.push(`${candidate.width}×${candidate.height}`);
        }
        const hostName = safeHost(candidate.url);
        if (hostName) parts.push(hostName);
        sub.textContent = parts.join(" · ");

        meta.append(top, sub);

        const copyBtn = document.createElement("button");
        copyBtn.type = "button";
        copyBtn.className = "smf-btn smf-btn-block";
        copyBtn.textContent = "Copy mã để tải tại app trên máy";
        copyBtn.title = "Sao chép mã đã encode để dán vào app trên máy";
        copyBtn.addEventListener("click", () => {
          void copyCaptureCode({ items: [candidate] }, copyBtn);
        });

        const dlBtn = document.createElement("button");
        dlBtn.type = "button";
        dlBtn.className = "smf-btn smf-btn-primary smf-btn-block";
        dlBtn.textContent = "Tải ngay trên web";
        dlBtn.addEventListener("click", () => {
          void openCapture({ items: [candidate] });
        });

        row.append(meta, copyBtn, dlBtn);
        listEl.appendChild(row);
      }
    }

    // --- Event Handlers ---
    videoBarBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      const streams = getStreamableItems();
      const isYt = youtubeDetected || isYoutubeUrl(location.href);
      if (isYt && streams.length === 0) {
        void openCapture({ items: [] });
        return;
      }
      if (streams.length === 1) {
        void openCapture({ items: [streams[0]] });
        return;
      }
      if (streams.length === 0 && activeVideoEl) {
        const vSrc = activeVideoEl.currentSrc || activeVideoEl.src || "";
        if (isHttpUrl(vSrc)) {
          void openCapture({
            items: [
              {
                url: vSrc,
                media_kind: "video",
                delivery: /\.m3u8(\?|$)/i.test(vSrc) || /\.mpd(\?|$)/i.test(vSrc)
                  ? "manifest_ffmpeg"
                  : "direct_http",
                label: "Video",
                referer: location.href,
              },
            ],
          });
        }
        return;
      }
      videoMenuOpen = !videoMenuOpen;
      renderVideoBar();
    });

    videoBarCopyBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      const streams = getStreamableItems();
      const isYt = youtubeDetected || isYoutubeUrl(location.href);
      if (isYt && streams.length === 0) {
        void copyCaptureCode({ items: [] }, videoBarCopyBtn);
        return;
      }
      if (streams.length === 1) {
        void copyCaptureCode({ items: [streams[0]] }, videoBarCopyBtn);
        return;
      }
      if (streams.length === 0 && activeVideoEl) {
        const vSrc = activeVideoEl.currentSrc || activeVideoEl.src || "";
        if (isHttpUrl(vSrc)) {
          void copyCaptureCode(
            {
              items: [
                {
                  url: vSrc,
                  media_kind: "video",
                  delivery: /\.m3u8(\?|$)/i.test(vSrc) || /\.mpd(\?|$)/i.test(vSrc)
                    ? "manifest_ffmpeg"
                    : "direct_http",
                  label: "Video",
                  referer: location.href,
                },
              ],
            },
            videoBarCopyBtn,
          );
        }
      }
    });

    videoBarDismiss.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      videoBarDismissed = true;
      videoMenuOpen = false;
      renderVideoBar();
    });

    pillBtn.addEventListener("click", () => {
      if (captured.length === 0 && youtubeDetected) {
        void openCapture({ items: [] });
        return;
      }
      if (captured.length === 1) {
        void openCapture({ items: [captured[0]] });
        return;
      }
      drawerOpen = !drawerOpen;
      renderCornerUi();
    });

    pillCopyBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (captured.length === 0 && youtubeDetected) {
        void copyCaptureCode({ items: [] }, pillCopyBtn);
        return;
      }
      if (captured.length === 1) {
        void copyCaptureCode({ items: [captured[0]] }, pillCopyBtn);
      }
    });

    pillToggleBtn.addEventListener("click", () => {
      drawerOpen = !drawerOpen;
      renderCornerUi();
    });

    closeBtn.addEventListener("click", () => {
      drawerOpen = false;
      renderCornerUi();
    });

    openAllImagesBtn.addEventListener("click", () => {
      const imageCandidates = captured.filter((c) => c.media_kind === "image");
      if (imageCandidates.length > 0) {
        void openCapture({ items: imageCandidates });
      }
    });

    copyAllImagesBtn.addEventListener("click", () => {
      const imageCandidates = captured.filter((c) => c.media_kind === "image");
      if (imageCandidates.length > 0) {
        void copyCaptureCode({ items: imageCandidates }, copyAllImagesBtn);
      }
    });

    openPageBtn.addEventListener("click", () => {
      void openCapture({ items: [] });
    });

    copyPageBtn.addEventListener("click", () => {
      void copyCaptureCode({ items: [] }, copyPageBtn);
    });

    clearBtn.addEventListener("click", () => {
      captured = [];
      youtubeDetected = false;
      drawerOpen = false;
      renderCornerUi();
      renderVideoBar();
      void ext.runtime
        .sendMessage({ action: "CLEAR_TAB_MEDIA", routeKey: lastRouteKey })
        .catch(() => {});
    });

    imgHoverBtn.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      if (!hoveredImgEl) {
        return;
      }
      const imgSrc = hoveredImgEl.currentSrc || hoveredImgEl.src || "";
      if (!isHttpUrl(imgSrc)) {
        return;
      }
      const matched = findMatchingCapturedImage(imgSrc);
      const item = matched || {
        media_kind: "image",
        delivery: "direct_http",
        url: imgSrc,
        width: hoveredImgEl.naturalWidth || 0,
        height: hoveredImgEl.naturalHeight || 0,
        label: "Image",
        referer: location.href,
      };
      void openCapture({ items: [item] });
    });

    // --- Layer 3: Universal DOM Media Discovery & Hover Tracking ---
    function isQualifyingVideo(el) {
      if (!el || el.tagName?.toUpperCase() !== "VIDEO") {
        return false;
      }
      const rect = el.getBoundingClientRect();
      return rect.width >= MIN_VIDEO_WIDTH && rect.height >= MIN_VIDEO_HEIGHT;
    }

    function isSocialImageHoverTarget(el) {
      if (platform === "unknown" || !el || el.tagName?.toUpperCase() !== "IMG") {
        return false;
      }
      return isCapturableImgCandidate({
        src: el.currentSrc || el.src,
        naturalWidth: el.naturalWidth,
        naturalHeight: el.naturalHeight,
      });
    }

    function findElementAtPoint(x, y) {
      if (typeof document.elementsFromPoint !== "function") {
        return { video: null, img: null };
      }
      let foundVideo = null;
      let foundImg = null;
      const stack = document.elementsFromPoint(x, y);
      for (const node of stack) {
        if (node === host) {
          return { video: activeVideoEl, img: null };
        }
        if (node === imgHoverBtn) {
          return { video: activeVideoEl, img: hoveredImgEl };
        }
        if (!foundVideo && isQualifyingVideo(node)) {
          foundVideo = node;
        }
        if (!foundImg && isSocialImageHoverTarget(node)) {
          foundImg = node;
        }
      }
      return { video: foundVideo, img: foundImg };
    }

    function inspectMediaElementSrc(el) {
      if (!el || typeof el.tagName !== "string") {
        return;
      }
      const tag = el.tagName.toUpperCase();
      if (tag !== "VIDEO" && tag !== "AUDIO") {
        return;
      }
      const src = el.currentSrc || el.src || "";
      if (!isHttpUrl(src) || isOwnAppUrl(src)) {
        return;
      }
      const isManifest = /\.m3u8(\?|$)/i.test(src) || /\.mpd(\?|$)/i.test(src);
      const mediaKind = tag === "AUDIO" ? "audio" : "video";
      const width = tag === "VIDEO" ? el.videoWidth || 0 : 0;
      const height = tag === "VIDEO" ? el.videoHeight || 0 : 0;
      reportPageMedia([
        {
          id: `${mediaKind}-dom-${src.length}`,
          media_kind: mediaKind,
          delivery: isManifest ? "manifest_ffmpeg" : "direct_http",
          stream_type: isManifest ? (/\.mpd(\?|$)/i.test(src) ? "dash" : "hls") : "direct",
          url: src,
          audio_url: null,
          width,
          height,
          size_bytes: 0,
          mime_type: null,
          label: isManifest
            ? /\.mpd(\?|$)/i.test(src)
              ? "DASH Stream (.mpd)"
              : "HLS Stream (.m3u8)"
            : height > 0
              ? `${height}p Video`
              : mediaKind === "audio"
                ? "Audio"
                : "Video",
          referer: location.href,
          qualityScore: isManifest ? 900_000 : mediaKind === "video" ? 720_000 : 520_000,
          source: "dom",
          detectedAt: Date.now(),
        },
      ]);
    }

    document.addEventListener(
      "loadedmetadata",
      (event) => {
        inspectMediaElementSrc(event.target);
        if (isQualifyingVideo(event.target)) {
          activeVideoEl = event.target;
          renderVideoBar();
        }
      },
      true,
    );

    document.addEventListener(
      "play",
      (event) => {
        inspectMediaElementSrc(event.target);
        if (isQualifyingVideo(event.target)) {
          activeVideoEl = event.target;
          renderVideoBar();
        }
      },
      true,
    );

    document.addEventListener(
      "mousemove",
      (event) => {
        pendingPoint = { x: event.clientX, y: event.clientY, target: event.target };
        if (hoverRafPending) {
          return;
        }
        hoverRafPending = true;
        window.requestAnimationFrame(() => {
          hoverRafPending = false;
          const pt = pendingPoint;
          if (!pt) {
            return;
          }
          if (pt.target === host) {
            return;
          }
          if (pt.target === imgHoverBtn && hoveredImgEl) {
            positionImgHoverBtn(hoveredImgEl);
            return;
          }

          const { video, img } = findElementAtPoint(pt.x, pt.y);
          if (video) {
            if (activeVideoEl !== video) {
              activeVideoEl = video;
              videoMenuOpen = false;
            }
            renderVideoBar();
          } else if (!videoMenuOpen && activeVideoEl && !document.contains(activeVideoEl)) {
            activeVideoEl = null;
            renderVideoBar();
          }

          if (img) {
            hoveredImgEl = img;
            positionImgHoverBtn(img);
          } else {
            hideImgHoverBtn();
          }
        });
      },
      { passive: true },
    );

    window.addEventListener(
      "scroll",
      () => {
        if (activeVideoEl) {
          positionVideoBar();
        }
        if (hoveredImgEl) {
          positionImgHoverBtn(hoveredImgEl);
        }
      },
      { passive: true, capture: true },
    );

    window.addEventListener(
      "resize",
      () => {
        if (activeVideoEl) {
          positionVideoBar();
        }
        if (hoveredImgEl) {
          positionImgHoverBtn(hoveredImgEl);
        }
      },
      { passive: true },
    );

    // --- Layer 2: Structured JSON Hook Listener (FB / IG / TikTok) ---
    if (platform !== "unknown") {
      window.addEventListener("message", (event) => {
        if (event.source !== window || event.data?.source !== MSG_SOURCE) {
          return;
        }
        if (typeof event.data.text !== "string") {
          return;
        }
        const extracted = extractMediaFromJsonText(platform, event.data.text);
        if (extracted.length > 0) {
          const withReferer = extracted.map((c) => ({
            ...c,
            referer: c.referer || location.href,
          }));
          reportPageMedia(withReferer);
        }
      });
      window.postMessage({ source: READY_SOURCE }, window.location.origin);
    }

    // --- Background Sync & Push Listener ---
    ext.runtime.onMessage.addListener((msg) => {
      if (msg && msg.action === "TAB_MEDIA_UPDATED") {
        captured = Array.isArray(msg.items) ? msg.items : [];
        youtubeDetected = Boolean(msg.youtubeDetected) || isYoutubeUrl(location.href);
        renderCornerUi();
        renderVideoBar();
      }
    });

    try {
      const initial = await ext.runtime.sendMessage({ action: "GET_TAB_MEDIA" });
      if (initial?.ok) {
        captured = Array.isArray(initial.items) ? initial.items : [];
        youtubeDetected = Boolean(initial.youtubeDetected) || isYoutubeUrl(location.href);
      }
    } catch {
      // Ignore startup sync error.
    }

    // --- SPA Navigation Detection ---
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
        youtubeDetected = isYoutubeUrl(location.href);
        videoBarDismissed = false;
        videoMenuOpen = false;
        activeVideoEl = null;
        drawerOpen = false;
        hideImgHoverBtn();
        renderCornerUi();
        renderVideoBar();
      }
    }

    window.addEventListener("popstate", checkNavigation);
    window.setInterval(checkNavigation, NAV_POLL_MS);

    renderCornerUi();
    renderVideoBar();
  })().catch(() => {
    // Gracefully fail without disrupting host page.
  });
})();
