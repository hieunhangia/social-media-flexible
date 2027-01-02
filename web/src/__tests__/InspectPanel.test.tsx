import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { InspectPanel } from "../components/InspectPanel.tsx";
import type { InspectResult } from "../types/api.ts";

function makeInspectResult(overrides: Partial<InspectResult> = {}): InspectResult {
  return {
    source_url: "https://www.youtube.com/watch?v=demo123",
    platform: "youtube",
    media_kind: "video",
    title: "Demo Video",
    duration_seconds: 125,
    thumbnail_url: "/api/inspect/thumbnail/abcdef123456",
    video_options: [
      {
        id: "137",
        label: "1080p",
        ext: "mp4",
        height: 1080,
        width: 1920,
        fps: 30,
        vcodec: "h264",
        acodec: null,
        tbr_kbps: 4000,
        abr_kbps: null,
        filesize_bytes: null,
        has_video: true,
        has_audio: false,
        protocol: "https",
        note: null,
        language: null,
      },
    ],
    audio_options: [],
    default_video_id: "137",
    default_audio_id: null,
    item_count: 1,
    ...overrides,
  };
}

describe("InspectPanel", () => {
  it("renders video thumbnail with duration badge and opens/closes lightbox modal", async () => {
    const user = userEvent.setup();
    render(<InspectPanel result={makeInspectResult()} busy={false} onDownload={vi.fn()} />);

    const thumbImg = screen.getByAltText("Demo Video");
    expect(thumbImg).toHaveAttribute("src", "/api/inspect/thumbnail/abcdef123456");

    fireEvent.load(thumbImg);
    expect(screen.getByText("2:05")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Xem trước ảnh lớn" }));
    expect(await screen.findByRole("dialog", { name: "Xem trước ảnh" })).toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: "Xem trước ảnh" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Nhấn ảnh để xem lớn" }));
    expect(await screen.findByRole("dialog", { name: "Xem trước ảnh" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Đóng" }));
    expect(screen.queryByRole("dialog", { name: "Xem trước ảnh" })).not.toBeInTheDocument();
  });

  it("renders album cover with item count badge and lightbox subtitle", async () => {
    const user = userEvent.setup();
    render(
      <InspectPanel
        result={makeInspectResult({
          source_url: "https://www.instagram.com/p/album/",
          platform: "instagram",
          media_kind: "album",
          title: "IG Carousel",
          duration_seconds: null,
          video_options: [],
          default_video_id: null,
          item_count: 3,
        })}
        busy={false}
        onDownload={vi.fn()}
      />,
    );

    const img = screen.getByAltText("IG Carousel");
    fireEvent.load(img);
    expect(screen.getByText("3 tệp")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Xem trước ảnh lớn" }));
    expect(screen.getByText("Ảnh đại diện · 3 tệp")).toBeInTheDocument();
  });

  it("hides broken thumbnails on error and ignores unsafe or external preview URLs", () => {
    const { rerender } = render(
      <InspectPanel result={makeInspectResult()} busy={false} onDownload={vi.fn()} />,
    );
    const img = screen.getByAltText("Demo Video");
    fireEvent.error(img);
    expect(screen.queryByAltText("Demo Video")).not.toBeInTheDocument();

    rerender(
      <InspectPanel
        result={makeInspectResult({ thumbnail_url: "javascript:alert(1)" })}
        busy={false}
        onDownload={vi.fn()}
      />,
    );
    expect(screen.queryByRole("img")).not.toBeInTheDocument();

    rerender(
      <InspectPanel
        result={makeInspectResult({ thumbnail_url: "https://evil.example/thumb.jpg" })}
        busy={false}
        onDownload={vi.fn()}
      />,
    );
    expect(screen.queryByRole("img")).not.toBeInTheDocument();
  });
});
