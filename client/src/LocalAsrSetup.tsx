import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { AudioLines, CheckCircle2, RefreshCw } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import type { HubConnection } from "./connection.js";
import { z } from "zod";
import { asrJobSchema, asrStateSchema } from "../../src/client-protocol/asr-setup.js";
import { HubHttpError } from "./http-error.js";
import { t, useLocale } from "./i18n.js";
import "./local-asr-setup.css";

/** `sharedLocal`: a ready compatible service of another app on the same host,
 * such as QingYu. The host reports it only while that service can transcribe.
 * An unknown future kind still reads as a shared service, never as "not installed". */
const viewSchema = asrStateSchema.extend({ sharedLocal: z.string().min(1).max(64).optional().catch(undefined), ffmpegPresent: z.boolean().optional().catch(undefined) });
type AsrState = z.infer<typeof viewSchema>;
const sharedName = (kind: string) => kind === "qingyu-qwen" ? t("清语 · Qwen3-ASR 0.6B") : kind === "qingyu-sensevoice" ? t("SenseVoice · 轻量") : kind === "qingyu-xasr" ? "X-ASR" : t("本机兼容服务");
const phaseName = (phase?: string) => ({ checking: t("检查环境"), dependencies: t("安装语音依赖"), model: t("准备语音模型"), installing: t("安装转写服务"), service: t("启动语音服务"), completed: t("安装已完成") }[phase ?? ""] ?? t("正在准备"));
const errorName = (error?: string) => ({
  python_312_required: t("主机需要 Python 3.12，请先安装后重试。"), ffmpeg_required: t("主机需要 ffmpeg 和 ffprobe，请先安装后重试。"),
  insufficient_disk_space: t("主机存储空间不足，请释放空间或让 Bot 协助选择安装位置。"),
  service_port_in_use: t("语音端口已有服务运行。请先核对现有服务，安装器不会停止它。"),
  service_already_registered: t("已有语音后台服务配置，请先核对服务状态。"), installation_busy: t("另一个安装任务正在运行，请稍后刷新。"),
  installation_interrupted: t("上次安装已中断。请先刷新核对服务状态，再决定是否重试。"),
  configured_model_incomplete: t("已配置的模型不完整，请让 Bot 协助检查。"),
  service_manager_unavailable: t("当前主机会话无法注册后台服务。Mac 请登录桌面后重试；Linux 请先启用当前用户的 systemd 会话。"),
  service_start_timeout: t("服务未能在预期时间内启动，请检查主机安装日志。"),
}[error ?? ""] ?? t("安装未完成，请检查主机的 ASR 安装日志后重试。"));

export function LocalAsrSetup({ connection }: { connection: HubConnection }) {
  useLocale();
  const state = useSyncExternalStore(f => connection.subscribe(f), () => connection.state);
  const [view, setView] = useState<AsrState>(), [error, setError] = useState(""), [confirm, setConfirm] = useState(false), [sending, setSending] = useState(false);
  const receiptKey = `tarobot.asr-install.${connection.identity.hubPublicKey}`;
  const [pending, setPending] = useState(() => { try { return localStorage.getItem(receiptKey) ?? ""; } catch { return ""; } });
  const pendingRef = useRef(pending);
  const savePending = (id: string) => {
    pendingRef.current = id; setPending(id);
    try { if (id) localStorage.setItem(receiptKey, id); else localStorage.removeItem(receiptKey); } catch { /* Server receipt still deduplicates this mount. */ }
  };
  const generation = useRef(0);
  const viewRef = useRef<AsrState | undefined>(undefined);
  const mounted = useRef(false), reading = useRef(false), writing = useRef(false);
  const controller = useRef<AbortController | undefined>(undefined);
  const online = state.status === "online", owner = state.user?.role === "owner", supported = state.asrSetupAvailable === true;
  const refresh = async (force = false) => {
    if (!online || !owner || !supported || reading.current) return;
    const epoch = generation.current; reading.current = true; const abort = new AbortController(); controller.current = abort;
    const timer = setTimeout(() => abort.abort(), 15_000);
    try {
      const fresh = viewSchema.parse(await connection.http(force ? "/api/integrations/asr?refresh=1" : "/api/integrations/asr", { signal: abort.signal }));
      if (mounted.current && generation.current === epoch) { viewRef.current = fresh; setView(fresh); if (pendingRef.current && fresh.job?.requestId === pendingRef.current) savePending(""); setError(fresh.supported && fresh.error && !fresh.sharedLocal ? t("暂时无法核对语音服务状态，请刷新重试。") : ""); }
    } catch (failure) { if (mounted.current && generation.current === epoch) setError(failure instanceof HubHttpError && failure.status === 404 ? t("请更新主机后使用本地语音安装。") : t("暂时无法核对语音服务状态，请刷新重试。")); }
    finally { clearTimeout(timer); if (generation.current === epoch) reading.current = false; }
  };
  useEffect(() => {
    generation.current++; reading.current = false; mounted.current = true; viewRef.current = undefined; setView(undefined); setError(""); setConfirm(false);
    void refresh();
    const timer = setInterval(() => {
      if (document.visibilityState !== "visible") return;
      const current = viewRef.current;
      // Unsupported platforms (e.g. Windows) cannot run one-click installs; avoid periodic polling while keeping manual refresh.
      if (current && !current.supported && current.job?.status !== "running" && !pendingRef.current) return;
      void refresh();
    }, 5_000);
    return () => { generation.current++; mounted.current = false; clearInterval(timer); controller.current?.abort(); };
  }, [connection, online, owner, supported]);
  const install = async () => {
    if (writing.current || !online || !owner) return;
    const epoch = generation.current; writing.current = true; setSending(true); setConfirm(false); setError("");
    const requestId = pendingRef.current || crypto.randomUUID(); savePending(requestId);
    const abort = new AbortController(); const timer = setTimeout(() => abort.abort(), 15_000);
    try {
      const job = asrJobSchema.parse(await connection.http("/api/integrations/asr/install", { method: "POST", body: JSON.stringify({ requestId, model: true, service: true }), signal: abort.signal }));
      if (mounted.current && generation.current === epoch) { savePending(""); setView(previous => previous ? { ...previous, job } : previous); }
      if (generation.current === epoch) await refresh();
    } catch { if (mounted.current && generation.current === epoch) setError(t("尚未确认安装请求的结果，请刷新查看；不会自动重复安装。")); }
    finally { clearTimeout(timer); writing.current = false; if (mounted.current) setSending(false); }
  };
  const running = view?.job?.status === "running", ready = view?.running && view.managed;
  const registered = view?.autostart === "login" && !view.running;
  const shared = view && (view.qingYuSelected || (!ready && !view.legacyService)) ? view.sharedLocal : undefined;
  // A confirmation describes one situation. Withdraw it when that changes.
  useEffect(() => { setConfirm(false); }, [shared, view?.qingYuSelected, view?.qingYuUnavailable]);
  if (!owner) return null;
  return <section className="local-asr-setup" aria-label={t("本地语音转写")}>
    <header><AudioLines size={18}/><strong>{t("本地语音转写")}</strong><button type="button" className="icon" aria-label={t("刷新语音服务状态")} onClick={() => void refresh(true)} disabled={!online || !supported}><RefreshCw size={16}/></button></header>
    {!supported ? <p>{t("请更新主机后使用本地语音安装。")}</p> : !online ? <p>{t("连接恢复后即可操作")}</p> : <>
      {!view && !error && <p>{t("正在检查语音服务…")}</p>}
      {view && <>
        {view.qingYuUnavailable ? <p role="alert">{t("清语选中的本机语音服务暂不可用。请在清语中启动服务或切换引擎后刷新。")}</p> :
        <div className="asr-status-line">{ready || shared ? <CheckCircle2 size={16}/> : running ? <BusyMark size={16}/> : null}<span>{ready ? t("本地语音已启用") : view.legacyService ? t("检测到现有语音服务") : shared ? t("已检测到本机语音服务") : registered ? t("后台服务已注册，正在启动或暂时不可用") : running ? phaseName(view.job?.phase) : t("尚未启用本地语音")}</span></div>}
        {shared ? <>
          <dl><div><dt>{t("识别服务")}</dt><dd>{sharedName(shared)}</dd></div></dl>
          <p>{view.qingYuSelected ? t("本地转写跟随清语的选择，切换引擎后从下一条录音生效。") : t("TaroBird 会共用这台主机上已就绪的服务，无需再装一份。该服务仍由原应用管理。")}</p>
          {view.ffmpegPresent === false && <p role="alert">{t("主机未检测到 ffmpeg，语音可能无法转写。请在 Bot 所在主机安装 ffmpeg 后刷新。")}</p>}
          {registered ? <p>{t("后台服务已注册，正在启动或暂时不可用")}</p> : running && <p role="status">{phaseName(view.job?.phase)}</p>}
        </> : <dl><div><dt>{t("语音模型")}</dt><dd>{view.modelPresent ? t("已就绪") : t("未安装")}</dd></div><div><dt>{t("内存回收")}</dt><dd>{view.watchdog ? !view.watchdog.available ? t("看门狗不可用") : view.watchdog.enabled ? t("已开启") : t("已关闭") : t("待确认")}</dd></div>{view.watchdog?.memoryBytes != null && <div><dt>{t("当前内存")}</dt><dd>{(view.watchdog.memoryBytes / 1024 ** 3).toFixed(1)} GB</dd></div>}</dl>}
        {view.job?.status === "running" && ready && <p role="status">{phaseName(view.job.phase)}</p>}
        {!ready && view.job && ["failed", "interrupted"].includes(view.job.status) && <p role="alert">{errorName(view.job.error)}</p>}
        {view.legacyService && !shared && <p>{t("现有语音服务可继续使用。如需交由 TaroBird 管理，请让 Bot 协助迁移。")}</p>}
        {!view.qingYuSelected && !view.qingYuUnavailable && (!view.supported ? !shared && <p>{t("Windows 暂不支持一键安装此服务，可让 Bot 协助检查兼容环境。")}</p> : !view.error && !registered && !view.legacyService && !ready && !running && !sending && !pending && !error && !confirm && <button type="button" className={shared ? "asr-own-install" : undefined} onClick={() => setConfirm(true)}>{shared ? t("改为安装 TaroBird 自带服务") : t("安装并启用本地语音")}</button>)}
        {confirm && !view.qingYuSelected && !view.qingYuUnavailable && <div className="asr-confirm">{shared && <p>{t("这台主机已有可用的本机语音服务，通常无需再装。继续后 TaroBird 会优先使用自带服务。")}</p>}<p>{view.modelPresent ? t("已检测到模型，将复用现有模型并启用当前用户后台服务。") : t("将在当前主机下载依赖和约 2 GB 模型，并启用当前用户后台服务。已有完整模型会复用，安装前会检查空间。")}</p><div><button type="button" className="primary" onClick={() => void install()}>{t("确认安装")}</button><button type="button" onClick={() => setConfirm(false)}>{t("取消")}</button></div></div>}
      </>}
    </>}
    {pending && !sending && online && supported && <div role="status"><p>{t("安装请求尚待确认，可刷新查看或用同一请求编号重试。")}</p><button type="button" onClick={() => void install()}>{t("确认上次安装请求")}</button></div>}
    {sending && <p role="status">{t("正在提交安装请求…")}</p>}
    {error && <p role="alert">{error}</p>}
  </section>;
}
