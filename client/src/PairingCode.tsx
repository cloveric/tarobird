import { writeClipboardText } from "./clipboard-write.js";
import { MAX_PAIRING_LINK_LENGTH, pairingLink, parsePairingLink, type PairingPayload } from "./pairing-link.js";
export { pairingLink, parsePairingLink, type PairingPayload } from "./pairing-link.js";
import { Camera, ClipboardPaste, Copy, ImageDown, ImagePlus, Maximize2, ScanLine, Settings } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { acquireDarkNativeStatusBar } from "./appearance.js";
import { isPhone, requestCameraStream, type CameraRequest } from "./camera-stream.js";
import { CreationDialog } from "./CreationDialog.js";
import { DesktopMenu } from "./DesktopMenu.js";
import { nativePlatform } from "./native.js";
import { HoldTracker, type HoldPoint } from "./qr-hold.js";
import { qrSaveError, qrSaveLabel, qrSaveTarget, saveQrImage } from "./qr-photo-save.js";
import { t, useLocale } from "./i18n.js";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

/** A save is bound to one live invitation: `key` identifies it and `valid`
 * reports, at the moment of the request, that it is neither expired nor replaced. */
export type QrSaveBinding = { key: string; valid: () => boolean };

/** Dense pairing payloads (for example HTTPS invites carrying a scoped CA
 * certificate or multiple routes) jump 3-4 QR versions under level M,
 * shrinking each module on screen and breaking phone-camera focus. Level L
 * stays standard ISO QR (compatible with every older App and external scanner)
 * while making each module larger and sharper on desktop displays. */
export function pairingQrErrorCorrectionLevel(text: string): "L" | "M" {
  return text.length > 400 ? "L" : "M";
}

export function PairingCode({ payload, save, textOverride, browserMode = false, hideQr = false, linkSlot }: { payload: PairingPayload; save?: QrSaveBinding; textOverride?: string; browserMode?: boolean; hideQr?: boolean; /** Shows the link, masked, with its copy button in this element instead of under the code. */ linkSlot?: HTMLElement | null }) {
  useLocale();
  const text = textOverride ?? pairingLink(payload);
  const [qr, setQr] = useState<{ text: string; url: string }>(); const [error, setError] = useState(false);
  const url = hideQr ? "" : qr?.text === text ? qr.url : "";
  const [copyState, setCopyState] = useState<{ text: string; status: "copied" | "manual" }>();
  const [enlarged, setEnlarged] = useState(false);
  const image = useRef<HTMLImageElement>(null), saveButton = useRef<HTMLButtonElement>(null), menuId = useId();
  const target = qrSaveTarget(), saveKey = save?.key;
  const [menu, setMenu] = useState<{ key: string; text: string; point: HoldPoint }>();
  const [saving, setSaving] = useState<{ key: string; busy: boolean; text: string; error?: boolean }>();
  const inflight = useRef(false), alive = useRef(true), current = useRef({ key: saveKey, text });
  current.current = { key: saveKey, text };
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  // Whole pixels per module and the standard four-module quiet zone keep the
  // finder/timing patterns readable for every automatically selected QR mask.
  useEffect(() => { if (hideQr) { setQr(undefined); setError(false); return; } let alive = true; setQr(undefined); setError(false); void import("qrcode").then((qr) => qr.toDataURL(text, { scale: 6, margin: 4, errorCorrectionLevel: pairingQrErrorCorrectionLevel(text) })).then((result) => { if (alive) setQr({ text, url: result }); }).catch(() => { if (alive) setError(true); }); return () => { alive = false; }; }, [text, hideQr]);
  // A menu or enlarged view belongs to the QR it was opened on; a new invitation closes both.
  useEffect(() => { setMenu(undefined); setEnlarged(false); }, [saveKey, text]);
  useEffect(() => {
    const node = image.current;
    if (!saveKey || !node) return;
    let lastTouch = 0;
    const tracker = new HoldTracker(point => { const live = current.current; if (live.key) setMenu({ key: live.key, text: live.text, point }); });
    const down = (event: PointerEvent) => {
      if (event.pointerType === "mouse" || !event.isPrimary || event.button !== 0) { tracker.cancel(); return; }
      lastTouch = Date.now();
      tracker.down(event.pointerId, { x: event.clientX, y: event.clientY }, node.getBoundingClientRect().top);
    };
    const move = (event: PointerEvent) => tracker.move(event.pointerId, { x: event.clientX, y: event.clientY });
    const cancel = () => tracker.cancel();
    const scroll = () => tracker.scroll(node.getBoundingClientRect().top);
    // Touch long press is ours; the platform's image callout would bypass the
    // invitation check and receipt. A mouse right click opens the same menu.
    const context = (event: MouseEvent) => {
      event.preventDefault();
      if (tracker.active || Date.now() - lastTouch < 1000 || (event as PointerEvent).pointerType === "touch") return;
      const live = current.current; if (live.key) setMenu({ key: live.key, text: live.text, point: { x: event.clientX, y: event.clientY } });
    };
    const hidden = () => { if (document.hidden) tracker.cancel(); };
    const drag = (event: DragEvent) => event.preventDefault();
    node.addEventListener("pointerdown", down); node.addEventListener("pointermove", move);
    node.addEventListener("pointerup", cancel); node.addEventListener("pointercancel", cancel); node.addEventListener("pointerleave", cancel);
    node.addEventListener("contextmenu", context); node.addEventListener("dragstart", drag);
    document.addEventListener("scroll", scroll, true); document.addEventListener("visibilitychange", hidden); window.addEventListener("blur", cancel);
    return () => {
      tracker.cancel();
      node.removeEventListener("pointerdown", down); node.removeEventListener("pointermove", move);
      node.removeEventListener("pointerup", cancel); node.removeEventListener("pointercancel", cancel); node.removeEventListener("pointerleave", cancel);
      node.removeEventListener("contextmenu", context); node.removeEventListener("dragstart", drag);
      document.removeEventListener("scroll", scroll, true); document.removeEventListener("visibilitychange", hidden); window.removeEventListener("blur", cancel);
    };
  }, [saveKey, !!url]);
  if (text.length > MAX_PAIRING_LINK_LENGTH) return <p role="alert">{t("配对信息过长，请减少备用线路后再试。")}</p>;
  const copy = async () => {
    try { await writeClipboardText(text); setCopyState({ text, status: "copied" }); }
    catch { setCopyState({ text, status: "manual" }); }
  };
  const busy = !!saving?.busy && saving.key === saveKey;
  /** Writes the image shown for the live invitation, once. Results for a
   * replaced, expired or unmounted invitation are discarded, never shown as its receipt. */
  const saveImage = async () => {
    setMenu(undefined);
    if (!save || inflight.current || !url || !save.valid()) return;
    const key = save.key, png = url;
    inflight.current = true;
    setSaving({ key, busy: true, text: target === "photos" ? t("正在保存到相册…") : t("正在保存二维码图片…") });
    const settled = () => alive.current && current.current.key === key && current.current.text === text;
    try {
      const outcome = await saveQrImage(png, target);
      if (!settled()) return;
      setSaving({ key, busy: false, text: !outcome.saved ? t("已取消保存") : outcome.delivery === "photos" ? t("已保存到相册") : outcome.delivery === "browser" ? t("已交给浏览器下载") : outcome.location ? t("已保存到 {0}", outcome.location) : t("已保存二维码图片") });
    } catch (cause) {
      if (settled()) setSaving({ key, busy: false, error: true, text: qrSaveError(cause, target) });
    } finally { inflight.current = false; }
  };
  const label = qrSaveLabel(target);
  const copyButton = <button type="button" onClick={() => void copy()}><Copy size={15}/>{browserMode ? t("复制浏览器链接") : payload.kind === "connect" ? t("复制连接信息") : t("复制配对信息")}</button>;
  const copyResult = copyState?.text === text && (copyState.status === "copied" ? <small role="status">{browserMode ? t("已复制浏览器链接。在目标浏览器中打开后点「配对此设备」，再核对 8 位配对码确认。") : t("已复制。在新设备选择「粘贴连接信息」；确认配对时也可粘贴到扫码窗口。")}</small> : <><small role="status">{t("无法自动复制，请选中下方信息复制。")}</small><textarea aria-label={t("可复制的配对信息")} readOnly value={text} onFocus={event => event.currentTarget.select()}/></>);
  return <>
    {!hideQr && (error ? <p role="alert">{t("线路信息过长，无法生成二维码。请复制配对信息，在新设备粘贴。")}</p> : url ? <img ref={image} className="pair-qr" data-save={saveKey ? "hold" : undefined} draggable={false} src={url} width={300} height={300} alt={browserMode ? t("浏览器配对二维码") : payload.kind === "connect" ? t("连接二维码") : t("确认新设备二维码")}/> : null)}
    <div className="pair-code-actions">
      {!linkSlot && copyButton}
      {!hideQr && url && <button type="button" onClick={() => { setMenu(undefined); if (save && !save.valid()) return; setEnlarged(true); }}><Maximize2 size={15} aria-hidden="true"/>{t("放大二维码")}</button>}
      {!hideQr && saveKey && url && <button ref={saveButton} type="button" disabled={busy} aria-busy={busy || undefined} onClick={() => void saveImage()}>{busy ? <BusyMark size={15}/> : <ImageDown size={15} aria-hidden="true"/>}{label}</button>}
      {!linkSlot && copyResult}
      {saving && saving.key === saveKey && <small role={saving.error ? "alert" : "status"} className={saving.error ? "error-text" : undefined}>{saving.text}</small>}
    </div>
    {/* The link carries a one-time invitation, so the page shows only its start. */}
    {linkSlot && createPortal(<><div className="pair-link-bar"><code aria-hidden="true">{text.slice(0, text.search(/[=#]/) + 1)}••••••••••••</code>{copyButton}</div>{copyResult}</>, linkSlot)}
    {enlarged && !hideQr && url && <CreationDialog title={t("放大二维码")} className="pair-qr-enlarged-dialog" close={() => setEnlarged(false)} closeLabel={t("关闭")}>
      <div className="pair-qr-enlarged-frame">
        <img className="pair-qr pair-qr-enlarged" draggable={false} src={url} alt={browserMode ? t("已放大的浏览器配对二维码") : payload.kind === "connect" ? t("已放大的连接二维码") : t("已放大的确认新设备二维码")}/>
      </div>
      <p className="pair-qr-enlarged-hint">{t("请将手机对准放大后的二维码；也可适当调高屏幕亮度后重试。")}</p>
    </CreationDialog>}
    {menu && menu.key === saveKey && menu.text === text && url && <DesktopMenu id={menuId} label={t("二维码操作")} open point={menu.point} placement="down-start" trigger={saveButton} portalTarget={image.current?.closest("dialog")} close={() => setMenu(undefined)}>
      <button type="button" role="menuitem" disabled={busy} onClick={() => void saveImage()}><ImageDown size={16}/>{label}</button>
      <button type="button" role="menuitem" onClick={() => void copy()}><Copy size={16}/>{browserMode ? t("复制浏览器链接") : payload.kind === "connect" ? t("复制连接信息") : t("复制配对信息")}</button>
    </DesktopMenu>}
  </>;
}
function cameraError(error: unknown): string {
  const name = error instanceof Error ? error.name : "";
  if (name === "NotAllowedError" || name === "SecurityError") return t("摄像头权限未开启。请在系统设置中允许访问，或选择二维码图片。");
  if (name === "NotFoundError" || name === "OverconstrainedError") return t("没有找到可用的摄像头，请选择二维码图片。");
  if (name === "NotReadableError" || name === "AbortError") return t("摄像头暂时无法使用。请关闭占用摄像头的应用后重试，或选择二维码图片。");
  return t("无法使用摄像头，请重试或选择二维码图片。");
}
const permissionDenied = (error: unknown) => error instanceof Error && (error.name === "NotAllowedError" || error.name === "SecurityError");
const SLOW_SCAN_HINT_MS = 6000;
/** The recognised code stays in its frame this long before the page moves on. */
const FOUND_HOLD_MS = 160;

export type PairingInputMode = "scan" | "text" | "image";
export function PairingScanner({ receive, close, initialMode = "scan", purpose = "connect", camera: prepared, desktopConnect = false, pasteInline }: { receive: (payload: PairingPayload) => void; close: () => void; initialMode?: PairingInputMode; purpose?: "connect" | "approve"; /** Asked for in the tap that opened this dialog; scanning starts with it at once. */ camera?: CameraRequest; desktopConnect?: boolean; pasteInline?: () => void }) {
  useLocale();
  const phone = isPhone();
  const video = useRef<HTMLVideoElement>(null), imageInput = useRef<HTMLInputElement>(null);
  const controls = useRef<{ stop: () => void; tryInverted: () => void } | undefined>(undefined), stream = useRef<MediaStream | undefined>(undefined);
  const cameraAbort = useRef<AbortController | undefined>(undefined);
  const operation = useRef(0), done = useRef(false), cameraBusy = useRef(false);
  const [error, setError] = useState(""), [phase, setPhase] = useState<"idle" | "starting" | "live" | "image" | "found">("idle");
  const [slowScan, setSlowScan] = useState(false);
  const textId = useId();
  const [mode, setMode] = useState<PairingInputMode>(initialMode), [text, setText] = useState("");
  const textMode = mode === "text";
  // Phones scan on a dark full screen. Pasting keeps the light page, where the
  // keyboard has room, and a picked image is read there as well.
  const immersive = phone && mode === "scan", immersed = useRef(immersive); immersed.current = immersive;
  useLayoutEffect(() => immersive ? acquireDarkNativeStatusBar() : undefined, [immersive]);
  const frame = useRef<HTMLCanvasElement>(null), closing = useRef<ReturnType<typeof setTimeout>>(undefined);
  const [denials, setDenials] = useState(0), rechecked = useRef(false);
  const stopCamera = () => {
    cameraAbort.current?.abort(); cameraAbort.current = undefined;
    controls.current?.stop(); controls.current = undefined;
    stream.current?.getTracks().forEach(track => track.stop()); stream.current = undefined;
    if (video.current) video.current.srcObject = null;
    cameraBusy.current = false;
  };
  useEffect(() => {
    done.current = false;
    if (prepared && initialMode === "scan") void scan(prepared.take);
    return () => { done.current = true; ++operation.current; clearTimeout(closing.current); stopCamera(); prepared?.release(); };
  }, []);
  useEffect(() => {
    if (phase !== "live") { setSlowScan(false); return; }
    rechecked.current = false; setDenials(0);
    const timer = setTimeout(() => { setSlowScan(true); controls.current?.tryInverted(); }, SLOW_SCAN_HINT_MS);
    return () => clearTimeout(timer);
  }, [phase]);
  const found = (value: string) => {
    if (done.current) return;
    const payload = parsePairingLink(value); receive(payload);
    // The result is final from here on: nothing below can read a second code.
    done.current = true; ++operation.current;
    const source = video.current, still = frame.current;
    const hold = immersed.current && !!source?.videoWidth && !!still && !matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (hold) { still.width = source.videoWidth; still.height = source.videoHeight; still.getContext("2d")?.drawImage(source, 0, 0); }
    stopCamera();
    if (!hold) { close(); return; }
    setError(""); setPhase("found"); closing.current = setTimeout(close, FOUND_HOLD_MS);
  };
  const scan = async (request = requestCameraStream) => {
    if (cameraBusy.current || done.current) return;
    cameraBusy.current = true; const current = ++operation.current;
    const abort = new AbortController();
    cameraAbort.current = abort;
    const active = () => !done.current && current === operation.current && !abort.signal.aborted;
    setError(""); setSlowScan(false); setPhase("starting");
    let ownedCamera: MediaStream | undefined;
    const releaseOwned = () => {
      ownedCamera?.getTracks().forEach(track => track.stop());
      if (ownedCamera && video.current && video.current.srcObject === ownedCamera) video.current.srcObject = null;
    };
    try {
      // Own the stream before giving it to the decoder, so closing during a
      // permission prompt or lazy import cannot leave a late camera running.
      // Keep getUserMedia before the dynamic import to preserve mobile user activation.
      const camera = await request(active);
      ownedCamera = camera;
      if (!active()) { releaseOwned(); return; }
      stream.current = camera;
      const { preferContinuousFocus, startPairingCameraScan } = await import("./qr-camera.js");
      if (!active()) {
        // Only stop this stale operation's own tracks; never tear down a newer operation's stream.
        releaseOwned();
        return;
      }
      if (!video.current) { stopCamera(); setPhase("idle"); return; }
      void preferContinuousFocus(camera);
      const failed = (cause: unknown) => {
        if (!active()) return;
        ++operation.current; stopCamera(); setPhase("idle"); setError(cameraError(cause));
      };
      for (const track of camera.getVideoTracks()) track.addEventListener("ended", () => failed(new Error("camera_ended")), { once: true });
      const scanner = await startPairingCameraScan(camera, video.current, {
        active,
        signal: abort.signal,
        onText: (value) => {
          found(value);
          return true;
        },
        onRejected: (e) => {
          if (active()) setError(e instanceof Error ? e.message : t("二维码无效"));
        },
        onError: failed,
      });
      if (!active()) {
        scanner.stop();
        releaseOwned();
      } else {
        controls.current = scanner;
      }
    } catch (e) {
      if (active()) { stopCamera(); setPhase("idle"); setError(cameraError(e)); if (permissionDenied(e)) setDenials(count => count + 1); }
      else releaseOwned();
    }
  };
  // Back from the system settings, or from another App that took the camera:
  // look once more. A second refusal waits for a tap, so nothing asks in a loop.
  const retry = useRef<() => void>(undefined); retry.current = () => {
    if (!immersed.current || document.visibilityState === "hidden" || phase !== "idle" || !error || rechecked.current) return;
    rechecked.current = true; void scan();
  };
  useEffect(() => {
    const returned = () => retry.current?.();
    document.addEventListener("visibilitychange", returned);
    return () => document.removeEventListener("visibilitychange", returned);
  }, []);
  // iOS asks only once. Android may ask again after a first refusal.
  const needsSettings = immersive && denials > (nativePlatform() === "ios" ? 0 : 1);
  const openSettings = () => { rechecked.current = false; void import("./notification-system-settings.js").then(settings => settings.openSystemAppSettings()).catch(() => setError(t("无法打开系统设置，请手动前往：设置 → TaroBird → 相机。"))); };
  const fromImage = async (file: File) => {
    const current = ++operation.current; stopCamera(); setError(""); setPhase("image");
    const active = () => !done.current && current === operation.current;
    let url: string | undefined;
    try {
      if (file.size > 10 * 1024 * 1024) throw new Error(t("二维码图片不能超过 10 MB"));
      url = URL.createObjectURL(file);
      const { decodeQrImage } = await import("./qr-image.js");
      if (!active()) return;
      const decoded = await decodeQrImage(url, active);
      if (!active() || decoded === undefined) return;
      found(decoded);
    } catch (e) { if (active()) setError(e instanceof Error ? e.message : t("无法识别二维码")); }
    finally { if (url) URL.revokeObjectURL(url); if (active()) setPhase("idle"); }
  };
  const toggleText = () => {
    ++operation.current; stopCamera();
    if (pasteInline && !textMode) { pasteInline(); return; }
    setPhase("idle"); setError(""); setMode(textMode ? "scan" : "text");
    if (textMode && phone) void scan();
  };
  const describeInput = () => {
    if (mode === "image") return t("选择、拖入或粘贴包含二维码的图片。整张截图也可以，无需先裁剪。");
    if (textMode) return purpose === "approve"
      ? t("在新设备的 8 位配对码页面展开「其他确认方式」，复制配对信息并粘贴到这里。")
      : t("复制已连接设备「添加设备」页面中的连接信息，并粘贴到这里。");
    if (purpose === "approve") return t("在新设备的 8 位配对码页面展开「其他确认方式」，扫描其中的确认二维码。");
    if (desktopConnect) return t("在原来的电脑上打开「{0}」，扫描其中的连接二维码。", t("设置 → 设备与网络 → 添加电脑 → 邀请另一台电脑"));
    return t("扫描已连接设备上「添加设备」页面的二维码。电脑：设置 → 设备与网络 → 添加设备；手机：我的 → 设备与网络 → 添加设备。");
  };
  const fromText = () => {
    setError("");
    try { found(text); }
    catch (e) { setError(e instanceof Error ? e.message : t("配对二维码无效")); }
  };
  return <CreationDialog title={textMode ? t("粘贴配对信息") : mode === "image" ? t("导入二维码图片") : immersive && purpose === "connect" ? t("扫描连接二维码") : t("扫描配对二维码")} className={`pairing-scanner${immersive ? " is-immersive" : ""}`} close={close} closeLabel={t("关闭")} onPaste={event => { const file = [...event.clipboardData?.files ?? []].find(item => item.type.startsWith("image/")); if (file) { event.preventDefault(); setMode("image"); void fromImage(file); } }} onDragOver={event => { if (event.dataTransfer.types.includes("Files")) { event.preventDefault(); event.dataTransfer.dropEffect = "copy"; } }} onDrop={event => { event.preventDefault(); const file = [...event.dataTransfer.files].find(item => item.type.startsWith("image/")); if (file) { setMode("image"); void fromImage(file); } }}>
    {!immersive && <p className="scanner-description">{describeInput()}</p>}
    {textMode ? <div className="scanner-text-label"><label htmlFor={textId}>{t("配对信息")}</label><textarea id={textId} className="scanner-text-input" value={text} maxLength={MAX_PAIRING_LINK_LENGTH} spellCheck={false} autoCapitalize="off" autoCorrect="off" placeholder={t("在此粘贴完整的配对信息")} onChange={event => setText(event.target.value)}/></div> : <div className={`scanner-viewfinder${phase === "live" ? " is-live" : ""}`}>
      <video ref={video} className="scanner-video" aria-hidden="true" autoPlay muted playsInline disablePictureInPicture onPlaying={() => { if (!done.current && cameraBusy.current && stream.current && video.current?.srcObject === stream.current) setPhase("live"); }}/>
      {immersive && <canvas ref={frame} className="scanner-frame" aria-hidden="true" hidden={phase !== "found"}/>}
      {phase !== "live" && phase !== "found" && <div className="scanner-placeholder" role="status">
        {phase === "starting" || phase === "image" ? <BusyMark size={32}/> : <ScanLine size={40} strokeWidth={1.25}/>}
        <strong>{phase === "starting" ? t("正在打开摄像头…") : phase === "image" ? t("正在识别图片…") : mode === "image" ? t("导入二维码图片") : t("准备扫描")}</strong>
        <span>{phase === "starting" ? t("如有提示，请允许摄像头访问。") : phase === "image" ? t("识别后会自动填入主机信息。") : mode === "image" ? t("选择原图可以保留更多二维码细节。") : t("打开摄像头，将二维码放入取景框。")}</span>
      </div>}
      {(phase === "live" || phase === "found") && <div className="scanner-reticle" data-found={phase === "found" || undefined} aria-hidden="true">{immersive && <svg viewBox="0 0 100 100" fill="none"><path d="M2 20V11a9 9 0 0 1 9-9h9M80 2h9a9 9 0 0 1 9 9v9M98 80v9a9 9 0 0 1-9 9h-9M20 98h-9a9 9 0 0 1-9-9v-9"/></svg>}</div>}
      {immersive && (phase === "live" || phase === "found") && <div className="scanner-guide" role="status">{slowScan ? <span>{t("仍未识别？请移近屏幕、在电脑上点「放大二维码」，或改用下方图片导入 / 粘贴配对信息。")}</span> : <>
        <strong>{purpose === "approve" ? t("对准新设备上的确认二维码") : t("对准电脑或已连手机上的二维码")}</strong>
        <span>{purpose === "approve" ? t("识别后自动填入配对码，再由你确认") : t("识别后自动进入核对页")}</span></>}</div>}
      {!immersive && phase === "live" && <div className={`scanner-live-hint${slowScan ? " is-slow" : ""}`} role="status">{slowScan ? t("仍未识别？请移近屏幕、在电脑上点「放大二维码」，或改用下方图片导入 / 粘贴配对信息。") : t("对准二维码，识别后自动继续")}</div>}
    </div>}
    {error && <p role="alert" className="error-text scanner-error">{error}</p>}
    <div className="scanner-actions">
      {textMode ? <button type="button" className="primary full" disabled={!text.trim()} onClick={fromText}>{t("使用配对信息")}</button> : <>
      {needsSettings && phase === "idle" && <button type="button" className="primary full" onClick={openSettings}><Settings size={18}/>{t("前往系统设置")}</button>}
      {mode !== "image" && !(immersive && (phase !== "idle" || needsSettings)) && <button type="button" className="primary full" disabled={phase !== "idle"} onClick={() => { setMode("scan"); void scan(); }}><Camera size={18}/>{phase === "live" ? t("正在扫描…") : phase === "starting" ? t("正在打开摄像头…") : t("打开摄像头")}</button>}
      <button type="button" className="scanner-image-button full" disabled={phase === "image"} onClick={() => imageInput.current?.click()}><ImagePlus size={18}/>{immersive ? t("从相册选图") : t("选择二维码图片")}</button>
      <input ref={imageInput} className="scanner-file-input" type="file" accept="image/*" aria-label={t("二维码图片")} tabIndex={-1} onChange={(event) => { const file = event.target.files?.[0]; event.target.value = ""; if (!file) return; if (immersive) setMode("image"); void fromImage(file); }}/>
      </>}
      {mode === "image" && <button type="button" className="scanner-text-button full" onClick={() => { ++operation.current; stopCamera(); setPhase("idle"); setError(""); setMode("scan"); if (phone) void scan(); }}>{t("改用摄像头扫描")}</button>}
      <button type="button" className="scanner-text-button full" onClick={toggleText}>{immersive && <ClipboardPaste size={18}/>}{textMode ? t("返回扫码") : pasteInline || immersive && purpose === "connect" ? t("粘贴连接信息") : t("粘贴配对信息")}</button>
    </div>
  </CreationDialog>;
}
