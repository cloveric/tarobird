import { useContext, useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { FolderOpen, MessageCircle } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import type { Conversation } from "../../src/client-protocol/index.js";
import { HOST_WEIXIN_PATH, weixinViewSchema, type WeixinCommand, type WeixinProblem, type WeixinView } from "../../src/client-protocol/weixin.js";
import { timeoutSignal } from "./abort-signals.js";
import type { HubConnection } from "./connection.js";
import { CreationDialog } from "./CreationDialog.js";
import { HubHttpError } from "./http-error.js";
import { getLocale, localeIntlTag, t, useLocale } from "./i18n.js";
import { RuntimeHostContext } from "./RuntimeHost.js";
import { SettingsGroupHeading } from "./SettingsParts.js";
import { draftWeixinRequest, type WeixinRequest } from "./weixin-request.js";
import { HostFolderBrowser, useWorkspaceFolderPicker } from "./WorkspacePicker.js";
import "./weixin-settings.css";

function problemText(problem: WeixinProblem, linked: boolean): string {
  switch (problem) {
    case "network": return linked ? t("连不上微信服务，正在自动重试。") : t("连不上微信服务，请检查网络后重试。");
    case "service_refused": return linked ? t("微信服务拒绝了请求，正在自动重试。") : t("微信服务拒绝了请求，请稍后重试。");
    case "service_changed": return t("微信服务返回的内容无法识别，部分消息可能没有处理。请检查 TaroBird 是否有更新。");
    case "untrusted_address": return t("微信服务返回了不可信的地址，已停止连接。");
    case "qr_expired": return t("二维码已过期，请重新连接。");
    case "pin_blocked": return t("数字输错次数过多，请稍后重新连接。");
    case "already_linked": return t("此微信账号已有助手连接。请先在手机微信里断开原连接，再连接 TaroBird。");
    case "confirm_expired": return t("没有等到你从微信发来的数字，请重新连接。");
    case "confirm_attempts": return t("微信发来的数字多次不对，已停止绑定。请重新连接。");
    case "session_expired": return t("微信登录已失效，请重新连接。");
    case "storage": return t("主机未能读取或保存微信连接记录。请检查磁盘空间，或清除连接后重新绑定。");
    case "reply_unconfirmed": return t("有一条回复未能确认是否送达，为避免重复没有再发。");
    case "bot_unavailable": return t("所选 Bot 现在不可用，微信消息暂时得不到回答。");
    case "folder_unavailable": return t("资料文件夹打不开或已被替换，请重新选择。");
  }
}
function commandError(cause: unknown): string {
  const code = cause instanceof HubHttpError ? cause.code : "";
  if (code === "local_controller_required") return t("只能在运行这台主机的电脑上设置微信。");
  if (code.startsWith("device_action_")) return t("设备签名验证未完成或已过期，请重试。");
  if (code === "weixin_bot_unavailable") return t("这个 Bot 现在不可用，请换一个 Bot 或稍后再试。");
  if (code === "weixin_folder_not_allowed") return t("不能选择这个文件夹。请选一个只放资料的普通文件夹，不要选主目录、系统文件夹或应用数据。");
  if (code === "weixin_folder_unavailable") return t("打不开这个文件夹。请确认它还在，并允许 TaroBird 访问。");
  if (code === "weixin_request_ended") return t("这条请求已经处理过或已过期。");
  if (code.startsWith("weixin_")) return t("微信连接状态已变化，请核对后重试。");
  return t("未能确认操作是否完成，请核对当前状态后重试。");
}
const timeText = (at: number) => new Intl.DateTimeFormat(localeIntlTag(getLocale()), { dateStyle: "medium", timeStyle: "short" }).format(at);

type Pending = { kind: "bot"; botId: string } | { kind: "folder"; folder: string } | { kind: "disconnect" };

/** Links the owner's WeChat with one Bot of this Host. The Host decides and
 * enforces what it may do; this page only shows it and signs each change. */
export function WeixinSettings({ connection, active, onBusy, openDraft }: { connection: HubConnection; active: boolean; onBusy: (busy: boolean) => void; openDraft?: (conversation: Conversation, savedText: string) => void }) {
  useLocale();
  const host = useContext(RuntimeHostContext), botLabel = useId(), codeLabel = useId();
  const state = useSyncExternalStore(notify => connection.subscribe(notify), () => connection.state);
  const online = state.status === "online", readable = online && active && state.weixinAvailable === true && state.user?.role === "owner";
  const [view, setView] = useState<WeixinView>(), [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState<string>(), [error, setError] = useState("");
  const [choice, setChoice] = useState(""), [pin, setPin] = useState(""), [pending, setPending] = useState<Pending>();
  const generation = useRef(0), mounted = useRef(true), flight = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useLayoutEffect(() => { onBusy(!!busy); return () => onBusy(false); }, [busy, onBusy]);

  const connecting = view?.connecting, attemptId = connecting?.attemptId;
  const poll = connecting ? 1_000 : 3_000;
  useEffect(() => {
    if (!readable) return;
    let stopped = false, timer: ReturnType<typeof setTimeout> | undefined;
    const read = async () => {
      const started = generation.current;
      try {
        const next = weixinViewSchema.parse(await connection.http(HOST_WEIXIN_PATH, { signal: timeoutSignal(15_000) }));
        // What a change returned meanwhile is newer than this answer.
        if (!stopped && started === generation.current) { setView(next); setFailed(false); }
      } catch { if (!stopped && started === generation.current) setFailed(true); }
      if (!stopped) timer = setTimeout(() => void read(), poll);
    };
    void read();
    return () => { stopped = true; clearTimeout(timer); };
  }, [connection, readable, poll]);
  useEffect(() => { setPin(""); }, [attemptId]);

  const run = async (label: string, work: () => Promise<WeixinView | undefined>) => {
    if (flight.current) return;
    flight.current = true; setBusy(label); setError("");
    try { const next = await work(); generation.current++; if (mounted.current && next) { setView(next); setFailed(false); } }
    catch (cause) { generation.current++; if (mounted.current) setError(commandError(cause)); }
    finally { flight.current = false; if (mounted.current) setBusy(undefined); }
  };
  const command = (label: string, value: WeixinCommand) => run(label, () => connection.weixinCommand(value));
  const confirmRequest = (request: WeixinRequest) => run(request.id, async () => {
    const bot = state.bots.find(item => item.id === request.botId);
    if (!bot) return undefined;
    const drafted = await draftWeixinRequest(connection, request, bot);
    if (mounted.current) openDraft?.(drafted.conversation, drafted.text);
    return drafted.view;
  });

  const disabled = !online || !!busy;
  const folder = view?.folder?.path;
  const picker = useWorkspaceFolderPicker(connection, disabled, folder ?? "", value => { picker.close(); setPending({ kind: "folder", folder: value }); });
  const botName = (id: string) => state.bots.find(item => item.id === id)?.name ?? t("已删除的 Bot");
  const bots = (view?.bots ?? []).filter(item => item.state !== "engine");
  const usable = bots.filter(item => item.state === "ready"), chosen = usable.some(item => item.id === choice) ? choice : usable[0]?.id ?? "";
  const botOptions = bots.map(item => <option key={item.id} value={item.id} disabled={item.state !== "ready"}>{item.state === "ready" ? botName(item.id) : item.state === "offline" ? t("{0}（未运行）", botName(item.id)) : t("{0}（需要更新）", botName(item.id))}</option>);

  const alerts = <>
    {failed && online && <p role="alert" className="settings-warning">{t("未能读取微信连接状态，正在重试。")}</p>}
    {error && <p role="alert" className="settings-warning">{error}</p>}
  </>;
  const scope = <SettingsGroupHeading scope="host" host={host}>{t("微信连接")}</SettingsGroupHeading>;
  if (state.user && state.user.role !== "owner") return <div className="weixin-settings">{scope}<p className="settings-note muted">{t("仅主机所有者可以连接微信。")}</p></div>;
  if (!view) return <div className="weixin-settings">{scope}{alerts}{!failed && <p role="status" className="settings-note muted">{!online ? t("连接恢复后即可操作") : t("正在读取…")}</p>}</div>;

  const limits = <ul className="weixin-limits">
    <li>{t("只有你扫码的微信能用；群聊和其他人发来的消息都不处理。")}</li>
    <li>{t("这是单独的聊天，不会带入这个 Bot 已有的对话、记忆或工作区，也不能操作电脑、上网或改动已有文件。")}</li>
    <li>{t("聊天内容会经过腾讯；你发的内容和用到的资料会交给所选 Bot 的模型服务。")}</li>
  </ul>;
  const linked = !!view.botId && !connecting;
  const status = view.phase === "active" ? t("已连接") : view.phase === "offline" ? t("连接中断，正在重试") : view.phase === "paused" ? t("已停用") : view.phase === "expired" ? t("登录已失效") : view.phase === "connecting" ? t("正在绑定") : t("未连接");

  if (!view.manageable) return <div className="weixin-settings">{scope}
    <div className="settings-group"><div className="settings-row"><div className="settings-row-text"><span>{status}</span><small>{t("请在运行这台主机的电脑上，打开 TaroBird 的「设置 → 微信」来连接或更改。")}</small></div></div></div>{alerts}
  </div>;

  return <div className="weixin-settings">
    {scope}
    {!linked && <p className="settings-lede">{t("用自己的微信和一个 Bot 聊天，也可以让它阅读一个文件夹里的资料、写成新文件。")}</p>}
    {view.problem && (view.phase !== "connecting" || view.problem === "service_changed") && <p role="status" className="settings-warning">{problemText(view.problem, linked && view.phase !== "expired")}</p>}
    {alerts}

    {connecting && <div className="weixin-connect" role="group" aria-label={t("正在绑定")}>
      {connecting.step === "starting" && <p role="status"><BusyMark size={17}/> {t("正在取得二维码…")}</p>}
      {connecting.step === "scan" && connecting.qr && <><QrImage text={connecting.qr}/><p role="status">{t("用手机微信扫描二维码，确认连接 TaroBird。")}</p></>}
      {connecting.step === "scanned" && <p role="status"><BusyMark size={17}/> {t("已扫码，请在手机微信里确认连接 TaroBird。")}</p>}
      {connecting.step === "pin" && <form onSubmit={event => { event.preventDefault(); if (pin && attemptId) { const value = pin; setPin(""); void command("pin", { action: "verify", attemptId, pin: value }); } }}>
        <label htmlFor={codeLabel}>{connecting.pinRejected ? t("数字不对，请重新输入手机微信上显示的数字。") : t("输入手机微信上显示的数字")}</label>
        <div><input id={codeLabel} autoFocus inputMode="numeric" autoComplete="off" maxLength={12} value={pin} aria-invalid={connecting.pinRejected || undefined} disabled={disabled} onChange={event => setPin(event.target.value.replace(/\D/g, ""))}/><button className="primary" disabled={disabled || !pin}>{t("确认")}</button></div>
      </form>}
      {connecting.step === "confirm" && connecting.code && <><p>{t("回到微信，把下方 6 位数字发给刚连接的助手，完成 TaroBird 身份验证。")}</p><output className="weixin-code" aria-label={t("要发送的数字")}>{connecting.code}</output><p role="status" className="muted"><BusyMark size={15}/> {t("正在等待你的消息…")}</p></>}
      <button type="button" className="secondary" disabled={disabled} onClick={() => void command("cancel", { action: "cancel", attemptId: attemptId! })}>{t("取消绑定")}</button>
    </div>}

    {!connecting && (!linked || view.phase === "expired") && <>
      {!linked && limits}
      <div className="settings-group">
        {!linked && <div className="settings-row">
          <div className="settings-row-text"><label htmlFor={botLabel}>{t("由哪个 Bot 回复")}</label><small>{usable.length ? t("目前支持这台主机上的 Claude Bot。") : t("这台主机上还没有可用的 Claude Bot。请先新建一个，或等它启动。")}</small></div>
          <select id={botLabel} value={chosen} disabled={disabled || !usable.length} onChange={event => setChoice(event.target.value)}>{!usable.length && <option value="">{t("没有可用的 Bot")}</option>}{botOptions}</select>
        </div>}
        <div className="settings-row">
          <div className="settings-row-text"><span>{linked ? t("重新连接微信") : t("连接微信")}</span><small>{t("用手机微信扫码连接 TaroBird。微信需支持助手插件。")}</small></div>
          <button type="button" className="primary" disabled={disabled || !(linked ? view.botId : chosen)} onClick={() => void command("connect", { action: "connect", botId: linked ? view.botId! : chosen, locale: getLocale() })}>{busy === "connect" ? <BusyMark size={16}/> : <MessageCircle size={16} aria-hidden="true"/>} {t("显示二维码")}</button>
        </div>
      </div>
      {!linked && view.problem === "storage" && <p className="settings-note"><button type="button" className="secondary" disabled={disabled} onClick={() => setPending({ kind: "disconnect" })}>{t("清除连接记录")}</button></p>}
    </>}

    {linked && <>
      {!!view.requests.length && <section className="weixin-requests" aria-label={t("待确认的请求")}>
        <SettingsGroupHeading>{t("待确认的请求")}</SettingsGroupHeading>
        <p className="settings-note muted">{t("这些来自微信，超出了授权范围，都没有执行。「去确认…」只会把原话放进新对话的输入框，由你修改后发送。")}</p>
        <ul>{view.requests.map(request => <li key={request.id}>
          <small className="muted">{t("来自微信 · {0}", timeText(request.createdAt))}</small>
          <blockquote>{request.text}</blockquote>
          <p className="weixin-risk">{t("发送后，{0} 会按它在 TaroBird 里的权限执行，可能修改或删除这台电脑上的文件，或联网操作。请先核对内容。", botName(request.botId))}</p>
          <div className="quick-actions">
            <button type="button" disabled={disabled} onClick={() => void command(request.id, { action: "close-request", requestId: request.id, outcome: "rejected" })}>{t("拒绝")}</button>
            <button type="button" disabled={disabled || !state.bots.some(item => item.id === request.botId)} onClick={() => void confirmRequest(request)}>{busy === request.id ? <BusyMark size={15}/> : null} {t("去确认…")}</button>
          </div>
          <small className="muted">{t("{0} 后自动失效", timeText(request.expiresAt))}</small>
        </li>)}</ul>
      </section>}
      <div className="settings-group">
        <div className="settings-row">
          <div className="settings-row-text"><span className="weixin-status" data-phase={view.phase}>{status}</span><small>{view.waiting ? t("正在处理 {0} 条消息", view.waiting) : view.lastMessageAt ? t("最近收到消息：{0}", timeText(view.lastMessageAt)) : t("在微信里发文字就能和 TaroBird 聊天。")}</small></div>
          {view.phase !== "expired" && <button type="button" disabled={disabled} onClick={() => void command("pause", { action: view.phase === "paused" ? "resume" : "pause" })}>{view.phase === "paused" ? t("恢复") : t("停用")}</button>}
        </div>
        <div className="settings-row">
          <div className="settings-row-text"><label htmlFor={botLabel}>{t("由哪个 Bot 回复")}</label><small>{t("目前支持这台主机上的 Claude Bot。")}</small></div>
          <select id={botLabel} value={view.botId} disabled={disabled} onChange={event => setPending({ kind: "bot", botId: event.target.value })}>{!bots.some(item => item.id === view.botId) && <option value={view.botId} disabled>{t("{0}（不可用）", botName(view.botId!))}</option>}{botOptions}</select>
        </div>
        <div className="settings-row weixin-folder">
          <div className="settings-row-text"><span>{t("资料文件夹")}</span>{folder && <code>{folder}</code>}<small>{folder ? t("可以阅读里面的文本文件，不含子文件夹。写好的内容存为「TaroBird 结果」里的新文件，不会改动原件。") : t("未授权。选择后，可以在微信里让它总结资料、写成新文件。")}</small></div>
          <div className="quick-actions">
            {folder && <button type="button" disabled={disabled} onClick={() => void command("folder", { action: "select-folder", folder: null })}>{t("取消授权")}</button>}
            <button type="button" disabled={disabled || picker.choosing} {...picker.buttonProps}>{picker.choosing ? <BusyMark size={15}/> : <FolderOpen size={15} aria-hidden="true"/>} {folder ? t("更换…") : t("选择…")}</button>
          </div>
        </div>
        {picker.browse && <HostFolderBrowser connection={connection} initialPath={picker.browse.path} disabled={disabled} actionLabel={t("选择")} useCurrentLabel={t("选择当前文件夹")} onPick={value => { picker.close(); setPending({ kind: "folder", folder: value }); }}/>}
        <div className="settings-row">
          <div className="settings-row-text"><span>{t("解除绑定")}</span><small>{t("停止收发并删除这台电脑上的微信凭据。已写好的文件会保留。")}</small></div>
          <button type="button" className="text-danger" disabled={disabled} onClick={() => setPending({ kind: "disconnect" })}>{t("解除绑定")}</button>
        </div>
      </div>
      {limits}
    </>}

    {pending && <CreationDialog title={pending.kind === "bot" ? t("改由 {0} 回复？", botName(pending.botId)) : pending.kind === "folder" ? t("授权这个文件夹？") : t("解除微信绑定？")} close={() => setPending(undefined)} closeLabel={t("关闭确认")}>
      {pending.kind === "folder" && <><p><code>{pending.folder}</code></p><p className="muted">{t("微信里的 Bot 会看到其中文本文件的名字，需要时把整份内容交给模型服务。请不要放入密码等敏感资料。")}</p><p className="muted">{t("微信只会收到结论和新文件名，不会收到整份资料。")}</p></>}
      {pending.kind === "bot" && <p className="muted">{t("正在处理的消息会停止，待确认的请求会清空，新 Bot 看不到之前的微信聊天。资料文件夹的授权保持不变。")}</p>}
      {pending.kind === "disconnect" && <p className="muted">{t("TaroBird 会清除正在处理的消息和待确认的请求。还需在手机微信里手动断开助手连接。")}</p>}
      <div className="quick-actions"><button type="button" onClick={() => setPending(undefined)}>{t("取消")}</button><button type="button" className={pending.kind === "disconnect" ? "text-danger" : "primary"} disabled={disabled} onClick={() => {
        const action = pending; setPending(undefined);
        void command(action.kind, action.kind === "bot" ? { action: "select-bot", botId: action.botId } : action.kind === "folder" ? { action: "select-folder", folder: action.folder } : { action: "disconnect" });
      }}>{pending.kind === "bot" ? t("更换") : pending.kind === "folder" ? t("授权") : t("解除绑定")}</button></div>
    </CreationDialog>}
  </div>;
}

/** Drawn here from the text the Host passed on; the text is never opened or stored. */
function QrImage({ text }: { text: string }) {
  const [image, setImage] = useState<{ text: string; url: string }>(), [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true; setFailed(false);
    void import("qrcode").then(module => module.toDataURL(text, { scale: 6, margin: 4, errorCorrectionLevel: "M" })).then(url => { if (live) setImage({ text, url }); }).catch(() => { if (live) setFailed(true); });
    return () => { live = false; };
  }, [text]);
  if (failed) return <p role="alert" className="settings-warning">{t("二维码未能显示，请取消后重试。")}</p>;
  return image?.text === text ? <img className="weixin-qr" src={image.url} alt={t("微信绑定二维码")} draggable={false}/> : <div className="weixin-qr" aria-hidden="true"/>;
}
