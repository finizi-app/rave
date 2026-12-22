import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AttachmentPreviewer } from "../AttachmentPreviewer";
import type { Attachment } from "@/types/message";

/* Videos a browser cannot play (a phone's HEVC, often 10-bit HDR): the server's H.264 of them. */

const clip: Attachment = { id: "0", filename: "IMG_0001.MOV", content_type: "video/quicktime", size: 20_000_000, content_id: null, inline: false };

function fail(video: HTMLVideoElement, code: number) {
  Object.defineProperty(video, "error", { value: { code }, configurable: true });
  act(() => {
    fireEvent.error(video);
  });
}

describe("videos in the previewer", () => {
  it("play the original first, then the server's conversion when it does not decode", () => {
    render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId="a1" initialIndex={0} onClose={() => {}} videoTranscode />);
    const original = screen.getByTestId("attachment-video") as HTMLVideoElement;
    expect(original.getAttribute("src")).toBe("/api/f/0?account_id=a1");
    // Nothing loads while the user only looks.
    expect(original.getAttribute("preload")).toBe("none");
    act(() => {
      fireEvent.play(original);
    });
    fail(original, 4);
    const converted = screen.getByTestId("attachment-video") as HTMLVideoElement;
    expect(converted.getAttribute("src")).toBe("/api/f/0/video.mp4?account_id=a1");
    expect(converted.dataset.converted).toBe("1");
    // Play was pressed: the conversion loads and plays at once.
    expect(converted.getAttribute("preload")).toBe("auto");
    expect(converted.autoplay).toBe(true);
    expect(screen.getByRole("status").textContent).toContain("Converting the video");
    act(() => {
      fireEvent.loadedData(converted);
    });
    expect(screen.queryByRole("status")).toBeNull();
    // The conversion failing too: the download, saying why.
    fail(converted, 4);
    expect(screen.queryByTestId("attachment-video")).toBeNull();
    expect(screen.getByText(/can't be played in this browser/)).toBeTruthy();
  });

  it("ask for the conversion only once Play is pressed", () => {
    render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId={null} initialIndex={0} onClose={() => {}} videoTranscode />);
    // The browser gave up on the original before Play (it read the header anyway).
    fail(screen.getByTestId("attachment-video") as HTMLVideoElement, 4);
    const converted = screen.getByTestId("attachment-video") as HTMLVideoElement;
    expect(converted.getAttribute("src")).toBe("/api/f/0/video.mp4");
    // Waiting for Play like the original: nothing loaded, nothing said yet.
    expect(converted.getAttribute("preload")).toBe("none");
    expect(converted.autoplay).toBe(false);
    expect(screen.queryByRole("status")).toBeNull();
    act(() => {
      fireEvent.play(converted);
    });
    const playing = screen.getByTestId("attachment-video") as HTMLVideoElement;
    expect(playing.getAttribute("preload")).toBe("auto");
    expect(screen.getByRole("status").textContent).toContain("Converting the video");
  });

  it("switch when the original loads without a picture, and keep its sound if the conversion fails", () => {
    render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId={null} initialIndex={0} onClose={() => {}} videoTranscode />);
    const original = screen.getByTestId("attachment-video") as HTMLVideoElement;
    Object.defineProperty(original, "videoWidth", { value: 0 });
    act(() => {
      fireEvent.loadedMetadata(original);
    });
    const converted = screen.getByTestId("attachment-video") as HTMLVideoElement;
    expect(converted.getAttribute("src")).toBe("/api/f/0/video.mp4");
    fail(converted, 4);
    const back = screen.getByTestId("attachment-video") as HTMLVideoElement;
    expect(back.getAttribute("src")).toBe("/api/f/0");
    Object.defineProperty(back, "videoWidth", { value: 0 });
    act(() => {
      fireEvent.loadedMetadata(back);
    });
    expect((screen.getByTestId("attachment-video") as HTMLVideoElement).getAttribute("src")).toBe("/api/f/0");
  });

  it("are a download at once without the conversion, or for files only this browser has", () => {
    const { unmount } = render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId={null} initialIndex={0} onClose={() => {}} />);
    fail(screen.getByTestId("attachment-video") as HTMLVideoElement, 4);
    expect(screen.getByText(/can't be played in this browser/)).toBeTruthy();
    unmount();
    render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId={null} initialIndex={0} onClose={() => {}} urlOf={() => "blob:x"} videoTranscode />);
    fail(screen.getByTestId("attachment-video") as HTMLVideoElement, 4);
    expect(screen.queryByTestId("attachment-video")).toBeNull();
  });

  it("use the caller's address for the conversion", () => {
    render(<AttachmentPreviewer attachments={[clip]} baseUrl="" accountId={null} initialIndex={0} onClose={() => {}} urlOf={() => "/api/files/7/content"} videoUrlOf={() => "/api/files/7/video.mp4"} videoTranscode />);
    fail(screen.getByTestId("attachment-video") as HTMLVideoElement, 3);
    expect((screen.getByTestId("attachment-video") as HTMLVideoElement).getAttribute("src")).toBe("/api/files/7/video.mp4");
  });

  describe("posters", () => {
    afterEach(() => {
      vi.unstubAllGlobals();
    });

    /** Images that load at once with this size (jsdom loads none). */
    function stubImages(width: number, height: number) {
      class Loaded {
        naturalWidth = width;
        naturalHeight = height;
        onload: (() => void) | null = null;
        set src(_: string) {
          queueMicrotask(() => this.onload?.());
        }
      }
      vi.stubGlobal("Image", Loaded);
    }

    it("show a mail attachment's thumbnail before Play and size the player from it", async () => {
      stubImages(144, 256);
      render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId="a1" initialIndex={0} onClose={() => {}} videoTranscode videoThumbs />);
      const video = screen.getByTestId("attachment-video") as HTMLVideoElement;
      expect(video.getAttribute("poster")).toBe("/api/f/0/thumb?account_id=a1");
      await act(async () => {});
      expect(video.style.aspectRatio).toBe(`${144 / 256} / 1`);
      expect(video.style.getPropertyValue("--video-ratio")).toBe(String(144 / 256));
      expect(video.className).toContain("w-[min(100cqw,calc(var(--video-ratio)*100cqh))]");
      // Play's metadata says nothing new: the box stays.
      Object.defineProperty(video, "videoWidth", { value: 1080 });
      Object.defineProperty(video, "videoHeight", { value: 1920 });
      act(() => {
        fireEvent.loadedMetadata(video);
      });
      expect(video.style.getPropertyValue("--video-ratio")).toBe(String(144 / 256));
      // The conversion keeps the size and the poster.
      fail(video, 4);
      const converted = screen.getByTestId("attachment-video") as HTMLVideoElement;
      expect(converted.dataset.converted).toBe("1");
      expect(converted.style.getPropertyValue("--video-ratio")).toBe(String(144 / 256));
      expect(converted.getAttribute("poster")).toBe("/api/f/0/thumb?account_id=a1");
    });

    it("use the caller's thumbnail (Files) and none without video thumbnails", () => {
      const { unmount } = render(
        <AttachmentPreviewer attachments={[clip]} baseUrl="" accountId={null} initialIndex={0} onClose={() => {}} urlOf={() => "/api/files/7/content"} posterUrlOf={() => "/api/files/7/thumb?v=e1"} />,
      );
      expect(screen.getByTestId("attachment-video").getAttribute("poster")).toBe("/api/files/7/thumb?v=e1");
      unmount();
      render(<AttachmentPreviewer attachments={[clip]} baseUrl="/api/f" accountId={null} initialIndex={0} onClose={() => {}} />);
      const video = screen.getByTestId("attachment-video") as HTMLVideoElement;
      expect(video.getAttribute("poster")).toBeNull();
      // Without a poster the video's own size, once known, is kept from then on.
      Object.defineProperty(video, "videoWidth", { value: 1920 });
      Object.defineProperty(video, "videoHeight", { value: 1080 });
      act(() => {
        fireEvent.loadedMetadata(video);
      });
      expect(video.style.aspectRatio).toBe(`${1920 / 1080} / 1`);
    });
  });
});
