import { useContext, useEffectEvent, useLayoutEffect, useRef, useState } from "react";
import { RuntimeHostActiveContext } from "./RuntimeHost.js";
import { isElectron } from "./desktop-bridge.js";
import { schedulePreview } from "./chat-thumbnail.js";
import { imageReservation, type ImageDimensions } from "./image-dimensions.js";

type Props = {
  blob?: Blob; url?: string; edge: number; alt: string; known?: ImageDimensions;
  draggable?: boolean; loaded?: (size: ImageDimensions) => void; failed?: () => void;
};

/** Only render a derivative where the parent owns the original-file drag.
 * Native image drags and all open/export paths must keep the original URL. */
export function ChatThumbnail(props: Props) {
  const { blob, url, edge, alt, known, draggable, loaded, failed } = props;
  const active = useContext(RuntimeHostActiveContext);
  const raster = isElectron() && blob && url && (blob.type === "image/jpeg" || blob.type === "image/png");
  const [fallback, setFallback] = useState<string>();
  if (raster && !active && fallback !== url) {
    return known ? <img src={imageReservation(known)} alt="" width={known.width} height={known.height}/> : null;
  }
  if (raster && draggable === false && fallback !== url && typeof ImageDecoder !== "undefined" && blob.size <= 16 * 1024 * 1024) {
    return <SampledImage key={url} blob={blob} edge={edge} alt={alt} known={known} loaded={loaded} fallback={() => setFallback(url)}/>;
  }
  return <img draggable={draggable} src={url ?? (known && imageReservation(known))}
    width={known?.width} height={known?.height} alt={url ? alt : ""} loading="lazy"
    onLoad={event => { if (url) loaded?.({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight }); }}
    onError={() => { if (url) failed?.(); }}/>;
}

function SampledImage({ blob, edge, alt, known, loaded, fallback }: Props & { blob: Blob; fallback: () => void }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [ready, setReady] = useState(false);
  const finish = useEffectEvent((size?: ImageDimensions) => {
    if (!size) { fallback(); return; }
    setReady(true);
    loaded?.(size);
  });
  useLayoutEffect(() => {
    const target = canvas.current!;
    const controller = new AbortController();
    // Keep the same lazy behavior for virtual rows and offscreen quotations.
    const observer = new IntersectionObserver(entries => {
      if (!entries.some(entry => entry.isIntersecting)) return;
      observer.disconnect();
      schedulePreview(blob, target, edge, controller.signal, finish);
    }, { rootMargin: "512px" });
    observer.observe(target);
    return () => {
      observer.disconnect();
      controller.abort();
      target.width = 0;
    };
  }, [blob, edge]);
  return <canvas ref={canvas} role="img" aria-label={alt} aria-busy={!ready}
    style={!ready && known ? { aspectRatio: `${known.width} / ${known.height}` } : undefined}/>;
}
