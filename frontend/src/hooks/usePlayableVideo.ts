import { useCallback, useEffect, useState } from "react";
import type { SyntheticEvent } from "react";

/**
 * Where a video player stands:
 * - `original`: the file as it is (most videos play);
 * - `converted`: the server's H.264 of it (capability `video_transcode`), after the original
 *   failed to decode (an iPhone's or Samsung's HEVC, often 10-bit HDR, in Chrome or Firefox on
 *   Linux) or loaded without a picture (Firefox plays the sound of such a video alone);
 * - `unplayable`: neither plays (no conversion on this server, or it failed);
 * - `broken`: the file could not be loaded at all (not a format question).
 */
export type VideoStage = "original" | "converted" | "unplayable" | "broken";

/** MediaError codes that mean the browser cannot decode the file (3 DECODE, 4 SRC_NOT_SUPPORTED). */
const UNDECODABLE = new Set([3, 4]);

/**
 * A `<video>` that falls back to the server's conversion when the original does not play, and
 * says so when neither does. `converted`: the conversion's URL, or null where the server has
 * none (then a failure is final at once).
 *
 * The server converts only what is asked for, so nothing may ask while the user only looks: the
 * players load nothing before Play (`preload="none"`, the poster shows), and the conversion's
 * element loads and plays by itself only once the user has pressed Play (`played`); before that
 * it waits for Play like the original did.
 */
export function usePlayableVideo(converted: string | null) {
  const [stage, setStage] = useState<VideoStage>("original");
  // The original loaded without a picture: if the conversion fails, its sound is still worth having.
  const [soundOnly, setSoundOnly] = useState(false);
  // Back on such an original after the conversion failed: it stays.
  const [settled, setSettled] = useState(false);
  // The conversion's first picture is not there yet.
  const [waiting, setWaiting] = useState(false);
  // The user has pressed Play (on either element).
  const [played, setPlayed] = useState(false);

  const toConverted = useCallback(() => {
    setStage("converted");
    setWaiting(true);
  }, []);

  const onError = useCallback(
    (e: SyntheticEvent<HTMLVideoElement>) => {
      const code = e.currentTarget.error?.code ?? 0;
      if (stage === "original") {
        if (!UNDECODABLE.has(code)) setStage("broken");
        else if (converted && !settled) toConverted();
        else setStage("unplayable");
      } else if (stage === "converted") {
        setWaiting(false);
        if (soundOnly) {
          setSettled(true);
          setStage("original");
        } else setStage("unplayable");
      }
    },
    [stage, converted, soundOnly, settled, toConverted],
  );

  const onLoadedMetadata = useCallback(
    (e: SyntheticEvent<HTMLVideoElement>) => {
      if (stage === "original" && converted && !settled && e.currentTarget.videoWidth === 0) {
        setSoundOnly(true);
        toConverted();
      }
    },
    [stage, converted, settled, toConverted],
  );

  const onReady = useCallback(() => setWaiting(false), []);
  const onPlay = useCallback(() => setPlayed(true), []);

  return {
    stage,
    /** The conversion is what plays. */
    isConverted: stage === "converted",
    /** The conversion was asked for (Play pressed) and its first picture has not come yet. */
    converting: stage === "converted" && waiting && played,
    /** The user has pressed Play: the conversion's element may load and play at once. */
    played,
    /** `preload` for the element: nothing before Play, the conversion at once after it. */
    preload: (stage === "converted" && played ? "auto" : "none") as "auto" | "none",
    /** `autoPlay` for the element: the conversion, once Play was pressed on the original. */
    autoPlay: stage === "converted" && played,
    onError,
    onLoadedMetadata,
    onReady,
    onPlay,
  };
}

/** Width over height, or null when not a usable size. */
export function ratioOf(width: number | null | undefined, height: number | null | undefined): number | null {
  return width && height && width > 0 && height > 0 ? width / height : null;
}

/**
 * The shape of a video's picture (width over height) before it plays, so its player keeps one
 * size from the start: through Play, and through the switch to the server's conversion (a new
 * element). From `known` (the sender's size: a chat message's `info.w`/`info.h`), else the
 * poster's own size once it has loaded (the server's frame, upright as the video is shown),
 * else the video's (`videoWidth`/`videoHeight`, which browsers give upright) once its metadata
 * is in. The first one known stays: a later answer never resizes the box.
 */
export function useVideoAspect(known: number | null, poster: string | null | undefined) {
  const [fromPoster, setFromPoster] = useState<number | null>(null);
  const [fromVideo, setFromVideo] = useState<number | null>(null);

  useEffect(() => {
    if (known || !poster) return;
    let live = true;
    const img = new Image();
    img.onload = () => {
      const r = ratioOf(img.naturalWidth, img.naturalHeight);
      if (live && r) setFromPoster(r);
    };
    img.src = poster;
    return () => {
      live = false;
      img.onload = null;
    };
  }, [known, poster]);

  const ratio = known ?? fromPoster ?? fromVideo;

  const onLoadedMetadata = useCallback(
    (e: SyntheticEvent<HTMLVideoElement>) => {
      const r = ratioOf(e.currentTarget.videoWidth, e.currentTarget.videoHeight);
      if (r && !ratio) setFromVideo(r);
    },
    [ratio],
  );

  return { ratio, onLoadedMetadata };
}
