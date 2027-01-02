import type { DownloadLinkResponse } from "../types/api.ts";
import { ApiError } from "./api.ts";
import { formatClientError } from "./format.ts";

export interface DownloadCallbacks {
  showToast: (message: string, variant?: "info" | "ok" | "warn" | "err") => void;
  onAuthFailure: (status: 401 | 403) => void;
  onExpired?: () => void;
}

export async function triggerTempDownload(
  fetchLinkFn: () => Promise<DownloadLinkResponse>,
  fallbackFilename: string,
  { showToast, onAuthFailure, onExpired }: DownloadCallbacks,
): Promise<void> {
  try {
    const link = await fetchLinkFn();
    if (!link?.url) {
      showToast("Không lấy được tệp tải về. Vui lòng thử lại.", "err");
      return;
    }
    const anchor = document.createElement("a");
    anchor.href = link.url;
    anchor.setAttribute("download", link.filename || fallbackFilename || "");
    anchor.rel = "noopener noreferrer";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    const mins = Math.max(1, Math.ceil((Number(link.expires_in_seconds) || 0) / 60));
    showToast(`Đang tải về máy (liên kết có hiệu lực ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
      onAuthFailure(err.status);
      return;
    }
    if (err instanceof ApiError && (err.status === 410 || err.status === 404)) {
      showToast(formatClientError(err, "Tệp này đã hết thời gian lưu và được dọn dẹp."), "warn");
      onExpired?.();
      return;
    }
    showToast(formatClientError(err, "Không thể tải tệp lúc này. Vui lòng thử lại."), "err");
  }
}

export async function copyTempLink(
  fetchLinkFn: () => Promise<DownloadLinkResponse>,
  { showToast, onAuthFailure, onExpired }: DownloadCallbacks,
): Promise<void> {
  try {
    const link = await fetchLinkFn();
    if (!link?.url) {
      showToast("Không lấy được liên kết chia sẻ.", "err");
      return;
    }
    if (!navigator.clipboard?.writeText) {
      showToast("Trình duyệt không hỗ trợ sao chép tự động.", "warn");
      return;
    }
    const absUrl = new URL(link.url, window.location.origin).toString();
    await navigator.clipboard.writeText(absUrl);
    const mins = Math.max(1, Math.ceil((Number(link.expires_in_seconds) || 0) / 60));
    showToast(`Đã sao chép liên kết (có hiệu lực ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
      onAuthFailure(err.status);
      return;
    }
    if (err instanceof ApiError && (err.status === 410 || err.status === 404)) {
      showToast(formatClientError(err, "Tệp này đã hết thời gian lưu và được dọn dẹp."), "warn");
      onExpired?.();
      return;
    }
    showToast(formatClientError(err, "Không thể sao chép liên kết. Vui lòng thử lại."), "err");
  }
}
