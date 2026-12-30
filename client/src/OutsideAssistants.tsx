import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { Check, ChevronRight, Cloud, Copy, Globe, Grip, Monitor, Plus, Server } from "lucide-react";
import { ASSISTANT_LEVELS, ownDomainOrigin, type AssistantAddress, type AssistantBots, type AssistantKind, type AssistantLevel, type AssistantRequest, type AssistantWay, type ConnectedAssistant, type OutsideAssistantsCommand, type OutsideAssistantsView } from "../../src/client-protocol/outside-assistants.js";
import { timeoutSignal } from "./abort-signals.js";
import { putOffAssistantRequest, showAssistantRequest, type ApprovalHost } from "./assistant-requests.js";
import { AssistantMark, assistantName } from "./assistant-brand.js";
import { Avatar, AvatarProvider } from "./Avatar.js";
import { BusyMark } from "./BusyMark.js";
import { writeClipboardText } from "./clipboard-write.js";
import type { Bot, HubConnection } from "./connection.js";
import { CreationDialog } from "./CreationDialog.js";
import { HubHttpError } from "./http-error.js";
import { getLocale, localeIntlTag, t, useLocale } from "./i18n.js";
import "./outside-assistants.css";

const wayName = (way: AssistantWay) => way === "relay" ? t("中转") : way === "own" ? t("我的域名") : way === "tailscale" ? "Tailscale" : way === "cloudflare" ? "Cloudflare" : t("本机");
const WAY_ICONS = { relay: Server, own: Globe, tailscale: Grip, cloudflare: Cloud, local: Monitor } as const;
const levelName = (level: AssistantLevel) => level === "read" ? t("只读") : level === "work" ? t("派活") : t("全部");
const levelDetail = (level: AssistantLevel, allBots: boolean) => level === "read" ? t("看 Bot、对话、进度、文件改动和额度")
  : level === "work" ? t("再加：开对话、发消息和文件、引导、停止、回答提问、批准权限")
  : allBots ? t("可改 Bot 设置（模型、权限等）、建 Bot 和群组，使用 TeamWork、定时任务和终端（需主机开启）")
  : t("可改所选 Bot 的设置（模型、权限等）、建群组，使用 TeamWork、定时任务和终端（需主机开启）");
const spaced = (code: string) => `${code.slice(0, 3)} ${code.slice(3)}`;

function since(at: number): string {
  const minutes = Math.floor((Date.now() - at) / 60_000), locale = localeIntlTag(getLocale());
  if (minutes < 1) return t("刚刚");
  const relative = new Intl.RelativeTimeFormat(locale, { numeric: "always" });
  if (minutes < 60) return relative.format(-minutes, "minute");
  if (minutes < 1440) return relative.format(-Math.floor(minutes / 60), "hour");
  if (minutes < 10_080) return relative.format(-Math.floor(minutes / 1440), "day");
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium" }).format(at);
}
/** What the assistant did last. The Host keeps the tool's name only. */
function lastAction(tool: string): string {
  switch (tool) {
    case "start_conversation": return t("开了新对话");
    case "send_message": return t("发了消息");
    case "steer": return t("引导了任务");
    case "stop": return t("停止了任务");
    case "answer_question": return t("回答了提问");
    case "list_conversations": case "read_conversation": case "search_messages": case "get_task": case "list_pending_questions": return t("看了对话");
    case "get_changes": return t("看了文件改动");
    case "get_file": return t("取了文件");
    case "get_usage": return t("看了额度");
    case "list_bots": case "list_engines": return t("看了 Bot 列表");
    case "create_bot": return t("建了 Bot");
    case "create_group": return t("建了群组");
    case "rename_conversation": return t("改了对话名称");
    case "archive_conversation": return t("归档了对话");
    case "list_schedules": return t("看了定时任务");
    case "create_schedule": return t("建了定时任务");
    case "change_schedule": return t("改了定时任务");
    case "list_teamworks": case "get_teamwork": return t("看了 TeamWork");
    case "run_teamwork": return t("运行了 TeamWork");
    case "stop_teamwork": return t("停止了 TeamWork");
    default: return tool.includes("terminal") ? t("用了终端") : tool;
  }
}
function problemText(way: AssistantWay, problem: NonNullable<AssistantAddress["problem"]>): string {
  switch (problem) {
    case "no_relay": return t("还没有设置中转。设置好后，这里会出现固定地址");
    case "not_installed": return way === "tailscale" ? t("这台电脑还没有安装 Tailscale") : t("这台电脑还没有安装 cloudflared");
    case "not_running": return t("Tailscale 没有运行，或还没有登录");
    case "permission_needed": return t("先点「去允许」，在网页上同意，再回来点「开启」");
    case "ports_in_use": return t("Tailscale 的公网端口都被占用了");
    case "unsupported": return t("现在的 Tailscale 不带公网入口。Mac 要用命令行版");
    case "port_unavailable": return t("没能打开本机端口，请重启 TaroBird 再试");
    case "unreachable": return t("这个网址还没连到这台电脑");
    case "failed": return t("没有成功，请重试");
  }
}
const helpLabel = (problem: AssistantAddress["problem"]) => problem === "not_installed" ? t("去下载") : problem === "permission_needed" ? t("去允许") : t("看说明");

function commandError(cause: unknown): string {
  const code = cause instanceof HubHttpError ? cause.code : "";
  if (code === "assistant_code_mismatch") return t("数字不一致，没有允许。请核对那个网页上的数字。");
  if (code === "assistant_request_expired") return t("这次连接已经过期或处理过了，请在助手那边重新连接。");
  if (code === "assistant_not_found") return t("这个助手已经断开了。");
  if (code === "bot_deleted") return t("有 Bot 已被删除，请重新选择。");
  if (code === "outside_assistants_off") return t("外部助手已关闭，请先打开开关。");
  if (code.startsWith("device_action_")) return t("设备签名验证未完成或已过期，请重试。");
  return t("未能确认操作是否完成，请核对当前状态后重试。");
}

function CopyButton({ text, primary = false, label }: { text: string; primary?: boolean; label?: string }) {
  const [state, setState] = useState<"copied" | "failed">();
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const copy = async () => {
    try { await writeClipboardText(text); setState("copied"); } catch { setState("failed"); }
    clearTimeout(timer.current); timer.current = setTimeout(() => setState(undefined), 1_800);
  };
  return <button type="button" className={primary ? "oa-button primary" : "oa-button"} aria-label={label} onClick={() => void copy()}>
    {state === "copied" ? <Check size={14} aria-hidden="true"/> : <Copy size={14} aria-hidden="true"/>}
    <span aria-live="polite">{state === "copied" ? t("已复制") : state === "failed" ? t("复制失败") : t("复制")}</span>
  </button>;
}

/** A narrow row breaks before the path, not inside it. */
const AddressText = ({ url }: { url: string }) => <code>{url.replace(/\/mcp$/, "")}{url.endsWith("/mcp") && <><wbr/>/mcp</>}</code>;
type Command = (command: OutsideAssistantsCommand, key: string) => Promise<boolean>;
/** `local` is where a tunnel or proxy on the Host has to send the owner's domain. */
type Addresses = { busy?: string; online: boolean; run: Command; openNetwork?: () => void; local?: string };
function OwnDomainRow({ address: { url, state, problem, helpUrl }, busy, online, run, local }: { address: AssistantAddress } & Addresses) {
  const [draft, setDraft] = useState<string>(), [invalid, setInvalid] = useState(false), note = useId(), open = useRef<HTMLButtonElement>(null);
  const working = busy === "own-domain", editing = draft !== undefined, target = local?.replace(/\/mcp$/, "");
  const close = () => { setDraft(undefined); setInvalid(false); requestAnimationFrame(() => open.current?.focus({ preventScroll: true })); };
  const save = async (value: string | null) => { if (await run({ action: "own-domain", url: value }, "own-domain")) close(); };
  const help = helpUrl && <a href={helpUrl} target="_blank" rel="noreferrer noopener">{t("看说明")}</a>;
  const guide = target && <small id={note}>{t("在隧道或反向代理里，把这个域名转到 {0}", target)} {help}</small>;
  return <li className="oa-row oa-own" data-way="own" data-state={state}>
    <span className="oa-tile" aria-hidden="true"><Globe size={18}/></span>
    <span className="oa-row-text">
      <strong>{t("我的域名")}<span className="oa-pill" data-tone="good">{t("固定地址")}</span></strong>
      {editing ? guide : <>
        {url && <AddressText url={url}/>}
        {problem ? <><small data-problem="">{problemText("own", problem)}</small>{guide}</> : state === "starting" ? <small>{t("正在检查…")}</small> : !url && <small>{t("有域名就填上，比如 mcp.example.com")}</small>}</>}
    </span>
    {!editing && <span className="oa-row-actions">
      {state === "ready" && url && <><span className="oa-ready">{t("可用")}</span><CopyButton text={url} label={t("复制{0}地址", t("我的域名"))}/></>}
      <button ref={open} type="button" className={url ? "oa-button is-quiet" : "oa-button primary"} aria-label={url ? t("修改我的域名") : t("填写我的域名")} disabled={!online || !!busy} onClick={() => setDraft(url?.replace(/^https:\/\/|\/mcp$/g, "") ?? "")}>{url ? t("修改") : t("填写")}</button>
    </span>}
    {editing && <form className="oa-own-form" onSubmit={event => { event.preventDefault(); const origin = ownDomainOrigin(draft); if (origin) void save(origin); else setInvalid(true); }}>
      <input autoFocus type="text" inputMode="url" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} maxLength={300} placeholder="mcp.example.com" aria-label={t("我的域名")} aria-invalid={invalid} aria-describedby={note}
        value={draft} disabled={working} onChange={event => { setDraft(event.target.value); setInvalid(false); }}
        onKeyDown={event => { if (event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); event.stopPropagation(); close(); } }}/>
      <span className="oa-own-buttons">
        {url && <button type="button" className="oa-button is-danger-text" disabled={!online || !!busy} onClick={() => void save(null)}>{t("移除")}</button>}
        <button type="button" className="oa-button" disabled={working} onClick={close}>{t("取消")}</button>
        <button type="submit" className="oa-button primary" disabled={!online || !!busy || !draft.trim()}>{working ? <BusyMark size={14}/> : t("保存")}</button></span>
      {invalid && <small className="oa-own-error" role="alert">{t("要填带域名的 https 网址，端口是 443，比如 mcp.example.com")}</small>}
    </form>}
  </li>;
}
function AddressRow({ address, ...rest }: { address: AssistantAddress } & Addresses) {
  return address.way === "own" ? <OwnDomainRow address={address} {...rest}/> : <SwitchRow address={address} {...rest}/>;
}
function SwitchRow({ address, busy, online, run, openNetwork }: { address: AssistantAddress } & Addresses) {
  const { way, state, url, problem, helpUrl, switchable } = address, Icon = WAY_ICONS[way];
  const turn = (on: boolean) => { if (way === "tailscale" || way === "cloudflare") void run({ action: "address", way, on }, `address:${way}`); };
  const working = busy === `address:${way}`, starting = state === "starting", consent = problem === "permission_needed";
  const detail = way === "tailscale" ? t("用 Tailscale 自带的公网入口（Funnel），只开放这一个地址")
    : way === "cloudflare" ? t("不用账号；新地址要等几分钟才能用，重启后会变，要重新连接") : way === "local" ? t("给这台电脑上的 Claude Code、Codex、Cursor 用") : "";
  return <li className="oa-row" data-way={way} data-state={state}>
    <span className="oa-tile" aria-hidden="true"><Icon size={18}/></span>
    <span className="oa-row-text">
      <strong>{wayName(way)}{way !== "local" && <span className="oa-pill" data-tone={address.fixed ? "good" : "warn"}>{address.fixed ? t("固定地址") : t("临时地址")}</span>}</strong>
      {url && way !== "local" ? <AddressText url={url}/> : <small data-problem={problem ? "" : undefined}>{problem ? problemText(way, problem) : starting ? way === "cloudflare" ? t("正在开启。新地址有时要等几分钟才生效") : t("正在开启…") : detail}</small>}
    </span>
    <span className="oa-row-actions">
      {state === "ready" && url && <><span className="oa-ready">{t("可用")}</span><CopyButton text={url} label={t("复制{0}地址", wayName(way))}/></>}
      {problem === "no_relay" && openNetwork && <button type="button" className="oa-button" onClick={openNetwork}>{t("去设置")}</button>}
      {problem && helpUrl && <a className="oa-button" href={helpUrl} target="_blank" rel="noreferrer noopener">{helpLabel(problem)}</a>}
      {switchable && (state === "ready"
        ? <button type="button" className="oa-button is-quiet" aria-label={t("停用 {0} 地址", wayName(way))} disabled={!online || !!busy} onClick={() => turn(false)}>{working ? <BusyMark size={14}/> : t("停用")}</button>
        : starting ? <button type="button" className="oa-button" aria-label={t("取消开启 {0} 地址", wayName(way))} disabled={!online || !!busy} onClick={() => turn(false)}><BusyMark size={14}/>{t("取消")}</button>
          : state === "off" && <button type="button" className={consent ? "oa-button" : "oa-button primary"} aria-label={t("开启 {0} 地址", wayName(way))} disabled={!online || !!busy} onClick={() => turn(true)}>{working ? <BusyMark size={14}/> : t("开启")}</button>)}
    </span>
  </li>;
}

/** Level and Bots, the same for a new assistant and a connected one. */
function AccessFields({ bots, level, chosen, disabled, onLevel, onBots }: { bots: readonly Bot[]; level: AssistantLevel; chosen: AssistantBots; disabled: boolean; onLevel: (level: AssistantLevel) => void; onBots: (bots: AssistantBots) => void }) {
  const name = useId(), toggle = (id: string) => {
    const next = chosen === "all" ? [id] : chosen.includes(id) ? chosen.filter(entry => entry !== id) : [...chosen, id];
    onBots(next);
  };
  return <>
    <fieldset className="oa-fields" disabled={disabled}><legend>{t("能做什么")}</legend>
      {(Object.keys(ASSISTANT_LEVELS) as AssistantLevel[]).map(value => <label key={value} className="oa-level">
        <input type="radio" name={name} value={value} checked={level === value} onChange={() => onLevel(value)}/>
        <span><strong>{levelName(value)}</strong><small>{levelDetail(value, chosen === "all")}</small></span>
      </label>)}
    </fieldset>
    <fieldset className="oa-fields" disabled={disabled}><legend>{t("能用哪些 Bot")}</legend>
      {chosen !== "all" && <small>{t("群组和话题里的所有 Bot 都必须在所选范围内。")}</small>}
      <div className="oa-bots">
        <label className="oa-bot is-all"><input type="checkbox" checked={chosen === "all"} onChange={() => onBots(chosen === "all" ? [] : "all")}/>{t("全部 Bot")}</label>
        {bots.map(bot => <label key={bot.id} className="oa-bot"><input type="checkbox" checked={chosen !== "all" && chosen.includes(bot.id)} onChange={() => toggle(bot.id)}/>
          <Avatar kind="bot" id={bot.id} name={bot.name} size={22}/><span>{bot.name}</span></label>)}
      </div>
    </fieldset>
  </>;
}
function useBots(connection: HubConnection): readonly Bot[] {
  return useSyncExternalStore(notify => connection.subscribe(notify), () => connection.state.bots);
}
const NO_CONVERSATIONS: never[] = [];

/** The question every owner device shows while an assistant waits. */
export function ApprovalDialog({ host, request }: { host: ApprovalHost; request: AssistantRequest }) {
  useLocale();
  const { connection } = host, bots = useBots(connection), name = assistantName(request);
  const [level, setLevel] = useState<AssistantLevel>("work"), [chosen, setChosen] = useState<AssistantBots>("all");
  const [busy, setBusy] = useState<"approve" | "reject">(), [error, setError] = useState("");
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const decide = async (command: OutsideAssistantsCommand, kind: "approve" | "reject") => {
    if (busy) return;
    setBusy(kind); setError("");
    // Decided: the request leaves the list and this dialog closes with it.
    try { await connection.outsideAssistantsCommand(command); }
    catch (cause) { if (mounted.current) setError(commandError(cause)); }
    finally { if (mounted.current) setBusy(undefined); }
  };
  return <AvatarProvider connection={connection} conversations={NO_CONVERSATIONS} directory={bots}>
    <CreationDialog className="oa-dialog oa-approval" mobilePage showHost={false} title={t("{0} 想连接 {1}", name, host.name)} closeLabel={t("稍后再说")} busy={!!busy} close={() => putOffAssistantRequest(connection, request.id)}>
      <div className="oa-code">
        <AssistantMark kind={request.kind}/>
        <p>{t("和 {0} 打开的网页显示的数字一致，再点允许", name)}{request.kind === "other" && <small>{t("允许后会回到 {0}", request.returnsTo)}</small>}</p>
        <strong aria-label={request.code.split("").join(" ")}>{spaced(request.code)}</strong>
      </div>
      <AccessFields bots={bots} level={level} chosen={chosen} disabled={!!busy} onLevel={setLevel} onBots={setChosen}/>
      {error && <p className="oa-error" role="alert">{error}</p>}
      <footer className="oa-footer">
        <button type="button" className="oa-button" disabled={!!busy} onClick={() => void decide({ action: "reject", requestId: request.id }, "reject")}>{busy === "reject" ? <BusyMark size={15}/> : t("拒绝")}</button>
        <button type="button" className="oa-button primary" disabled={!!busy || chosen !== "all" && !chosen.length} onClick={() => void decide({ action: "approve", requestId: request.id, code: request.code, level, bots: chosen }, "approve")}>{busy === "approve" ? <BusyMark size={15}/> : t("允许")}</button>
      </footer>
    </CreationDialog>
  </AvatarProvider>;
}
function AssistantDialog({ assistant, bots, busy, online, error, run, close }: { assistant: ConnectedAssistant; bots: readonly Bot[]; busy?: string; online: boolean; error: string; run: Command; close: () => void }) {
  const known = new Set(bots.map(bot => bot.id));
  // Deleted Bots stay in the saved list; saving again leaves them out.
  const saved: AssistantBots = assistant.bots === "all" ? "all" : assistant.bots.filter(id => known.has(id));
  const [level, setLevel] = useState(assistant.level), [chosen, setChosen] = useState<AssistantBots>(saved), [ending, setEnding] = useState(false);
  const same = level === assistant.level && (chosen === "all" || saved === "all" ? chosen === saved : [...chosen].sort().join() === [...saved].sort().join());
  const finish = async (command: OutsideAssistantsCommand, key: string) => { if (await run(command, key)) close(); };
  return <CreationDialog className="oa-dialog oa-assistant" mobilePage showHost={false} title={assistantName(assistant)} closeLabel={t("关闭")} busy={!!busy} close={close}>
    <div className="oa-about"><AssistantMark kind={assistant.kind}/><p>{assistant.lastUsedAt ? `${since(assistant.lastUsedAt)} · ${lastAction(assistant.lastTool ?? "")}` : t("已连接，还没用过")}
      <small>{t("{0} 连接 · 登录后回到 {1}", new Intl.DateTimeFormat(localeIntlTag(getLocale()), { dateStyle: "medium" }).format(assistant.createdAt), assistant.returnsTo)}</small></p></div>
    <AccessFields bots={bots} level={level} chosen={chosen} disabled={!!busy} onLevel={setLevel} onBots={setChosen}/>
    {error && <p className="oa-error" role="alert">{error}</p>}
    {ending ? <footer className="oa-footer is-ending"><p>{t("断开后它马上不能再用，要重新连接才行")}</p>
      <button type="button" className="oa-button" disabled={!!busy} onClick={() => setEnding(false)}>{t("取消")}</button>
      <button type="button" className="oa-button is-danger" disabled={!online || !!busy} onClick={() => void finish({ action: "revoke", id: assistant.id }, "revoke")}>{busy === "revoke" ? <BusyMark size={15}/> : t("断开")}</button></footer>
      : <footer className="oa-footer"><button type="button" className="oa-button is-danger-text" disabled={!online || !!busy} onClick={() => setEnding(true)}>{t("断开连接")}</button>
        <button type="button" className="oa-button primary" disabled={!online || !!busy || same || chosen !== "all" && !chosen.length} onClick={() => void finish({ action: "update", id: assistant.id, level, bots: chosen }, "update")}>{busy === "update" ? <BusyMark size={15}/> : t("保存")}</button></footer>}
  </CreationDialog>;
}

const CHOICES: AssistantKind[] = ["grok", "chatgpt", "claude", "muse", "poke", "claude-code", "codex", "cursor", "other"];
const LOCAL = new Set<AssistantKind>(["claude-code", "codex", "cursor"]);
const choiceName = (kind: AssistantKind) => kind === "other" ? t("其他") : assistantName({ kind, name: "" });
const choiceNote = (kind: AssistantKind) => kind === "chatgpt" ? t("含 Dot") : LOCAL.has(kind) ? t("本机") : kind === "other" ? t("支持 MCP 就行") : "";
const POKE_PAGE = "https://poke.com/settings/connections/integrations/new";
/** Claude's and Muse's servers call port 443 only. Muse also refuses to sign in at a bare IP address. */
const reachable = (kind: AssistantKind, url: string) => {
  if (kind !== "claude" && kind !== "muse") return true;
  try { const { port, hostname } = new URL(url); return port === "" && (kind === "claude" || !/^[\d.]+$|^\[/.test(hostname)); } catch { return false; }
};
/** The address to hand out: the owner's own domain first, then one that survives a restart. */
export function publicAddress(kind: AssistantKind, addresses: readonly AssistantAddress[]): AssistantAddress | undefined {
  const ready = addresses.filter(entry => entry.way !== "local" && entry.state === "ready" && entry.url);
  const fit = ready.filter(entry => reachable(kind, entry.url!));
  return fit.find(entry => entry.way === "own") ?? fit.find(entry => entry.fixed) ?? fit[0];
}
function CopyBox({ text, note, children }: { text: string; note?: string; children?: ReactNode }) {
  return <span className="oa-copy"><code>{text}</code><CopyButton text={text} primary/>{note && <small>{note}</small>}{children}</span>;
}
function Guide({ kind, view, ...rest }: { kind: AssistantKind; view: OutsideAssistantsView } & Addresses) {
  const name = choiceName(kind), local = view.addresses.find(entry => entry.way === "local")?.url, address = publicAddress(kind, view.addresses);
  const open = view.addresses.filter(entry => entry.way === "own" || entry.way === "tailscale" || entry.way === "cloudflare" && !entry.fixed);
  const narrowed = !address && view.addresses.some(entry => entry.way !== "local" && entry.state === "ready");
  const note = address && (address.fixed ? `${wayName(address.way)} · ${t("固定地址")}` : t("临时地址，重启后要重新连接"));
  const rows = <ul className="oa-card">{open.map(entry => <AddressRow key={entry.way} address={entry} {...rest}/>)}</ul>;
  const missing = <><span className="oa-need">{narrowed ? t("Claude 只能连 443 端口的地址，现有的地址不行。再开启一个：") : t("{0} 在云端运行，先开启一个公网地址：", kind === "other" ? t("云端的助手") : name)}</span>{rows}</>;
  const box = (text = address?.url) => text ? <CopyBox text={text} note={note}/> : missing;
  const allow = <li><span>{t("回到这里，数字一致就点允许。手机上也能允许")}</span></li>;
  if (kind === "muse") return <><ol className="oa-steps">
    {!address && <li><span>{t("先准备一个 Muse 连得上的地址")}<span className="oa-need">{open.some(entry => entry.way === "tailscale" && entry.state === "ready") || !open.some(entry => entry.way === "own") ? t("Muse 只支持带域名的网址，端口要是 443") : t("Muse 只支持带域名的网址，端口要是 443。有域名就填上；没有就开启一个，推荐 Tailscale")}</span>{rows}</span></li>}
    <li><span>{address ? <>{t("把这段话发给 Muse，它会自己建好连接")}{box(`Create a Custom Connector for a new remote MCP server, then connect to it:\nName: TaroBird\nTransport: remote streamable HTTP\nURL: ${address.url}\nAuth: OAuth`)}</> : t("地址可用后，这里会出现一段话，把它发给 Muse")}</span></li>
    <li><span>{t("点 Muse 给出的连接按钮，它会打开一个网页，显示 6 位数字")}</span></li>{allow}
    <li><span>{t("Muse 问能不能和这个网址共享信息时，也点允许")}</span></li></ol>
    {address && <p className="oa-need">{t("连不上时：刚开启的地址可能要等 10 分钟。还不行，就在浏览器登录 muse.ai，换个名字，在新对话里重发")}</p>}</>;
  let first: ReactNode, second: ReactNode = t("它会打开一个网页，显示 6 位数字");
  switch (kind) {
    case "grok": first = <>{t("在 Grok Bot 的「Connect apps」里选「Add a custom connector」，粘贴这个地址")}{box()}</>; break;
    case "chatgpt": first = <>{t("在网页版 ChatGPT 的「Plugins」页点 ＋，选「Add custom MCP server」，粘贴这个地址")}{box()}</>; break;
    case "claude": first = <>{t("在 Claude 的「设置 → 连接器」里选「添加自定义连接器」，粘贴这个地址")}{box()}</>; break;
    case "poke": first = <>{t("在 Poke 的新建连接页粘贴这个地址")} <a href={POKE_PAGE} target="_blank" rel="noreferrer noopener">{t("打开这一页")}</a>{box()}</>; break;
    case "claude-code": first = <>{t("在终端运行这两条命令")}{local && <CopyBox text={`claude mcp add --scope user --transport http tarobird ${local}\nclaude mcp login tarobird`} note={t("旧版没有 login，就在 Claude Code 里输入 /mcp 登录")}/>}</>; break;
    case "codex": first = <>{t("在终端运行这条命令")}{local && <CopyBox text={`codex mcp add tarobird --url ${local}`}/>}</>; break;
    case "cursor": first = <>{t("把这段加到 Cursor 的 mcp.json")}{local && <CopyBox text={JSON.stringify({ mcpServers: { tarobird: { url: local } } }, null, 2)}/>}</>;
      second = t("在 Cursor 的 MCP 设置里登录 tarobird。它会打开一个网页，显示 6 位数字"); break;
    default: first = <>{t("在助手里添加远程 MCP（Streamable HTTP），粘贴这个地址")}{box()}
      {local && <span className="oa-need">{t("助手就在这台电脑上，用这个：")}</span>}{local && <CopyBox text={local}/>}</>;
  }
  return <ol className="oa-steps"><li>{<span>{first}</span>}</li><li><span>{second}</span></li>{allow}</ol>;
}
function ConnectDialog({ view, error, close, ...rest }: { view: OutsideAssistantsView; error: string; close: () => void } & Addresses) {
  const [kind, setKind] = useState<AssistantKind>("grok"), name = useId();
  // Connected meanwhile: the new assistant is in the list behind this dialog.
  const known = useRef(new Set(view.assistants.map(entry => entry.id))), added = view.assistants.some(entry => !known.current.has(entry.id));
  useEffect(() => { if (added) close(); }, [added]);
  return <CreationDialog className="oa-dialog oa-connect" mobilePage showHost={false} title={t("连接助手")} closeLabel={t("关闭")} close={close}>
    <fieldset className="oa-fields"><legend>{t("选一个")}</legend>
      <div className="oa-choices">{CHOICES.map(value => <label key={value} className="oa-choice"><input type="radio" name={name} value={value} checked={kind === value} onChange={() => setKind(value)}/>
        <AssistantMark kind={value}/><span><strong>{choiceName(value)}</strong>{choiceNote(value) && <small>{choiceNote(value)}</small>}</span></label>)}</div>
    </fieldset>
    <h3 className="oa-guide-title">{kind === "other" ? t("连接其他助手") : t("连接 {0}", choiceName(kind))}</h3>
    <Guide key={kind} kind={kind} view={view} {...rest}/>
    {error && <p className="oa-error" role="alert">{error}</p>}
  </CreationDialog>;
}

function BotFaces({ assistant, bots }: { assistant: ConnectedAssistant; bots: readonly Bot[] }) {
  if (assistant.bots === "all") return <small className="oa-row-bots">{t("全部 Bot")}</small>;
  const known = bots.filter(bot => assistant.bots.includes(bot.id));
  if (!known.length) return <small className="oa-row-bots">{t("没有可用的 Bot")}</small>;
  return <span className="oa-faces" role="img" aria-label={known.map(bot => bot.name).join(", ")}>{known.slice(0, 3).map(bot => <Avatar key={bot.id} kind="bot" id={bot.id} name={bot.name} size={24}/>)}{known.length > 3 && <small>+{known.length - 3}</small>}</span>;
}

/** Which assistants outside this App may work with the Bots of this Host. */
export function OutsideAssistantsSettings({ connection, active, onBusy, openNetwork }: { connection: HubConnection; active: boolean; onBusy: (busy: boolean) => void; openNetwork?: () => void }) {
  useLocale();
  const state = useSyncExternalStore(notify => connection.subscribe(notify), () => connection.state), bots = state.bots;
  const online = state.status === "online", readable = online && active && state.outsideAssistantsAvailable === true && state.user?.role === "owner";
  const [view, setView] = useState<OutsideAssistantsView>(), [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState<string>(), [error, setError] = useState<{ text: string; dialog: boolean }>();
  const [connecting, setConnecting] = useState(false), [selected, setSelected] = useState<string>();
  const switchLabel = useId(), generation = useRef(0), mounted = useRef(true), flight = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useLayoutEffect(() => { onBusy(!!busy); return () => onBusy(false); }, [busy, onBusy]);

  // The Host says when something changed; the slow read only refreshes what
  // happens outside it (Tailscale, a new relay). Starting an address is quick.
  const revision = state.assistantsRevision ?? 0, poll = view?.addresses.some(entry => entry.state === "starting") ? 2_000 : view?.addresses.some(entry => entry.problem === "unreachable") ? 6_000 : 20_000;
  useEffect(() => {
    if (!readable) return;
    let stopped = false, timer: ReturnType<typeof setTimeout> | undefined;
    const read = async () => {
      const started = generation.current;
      try {
        const next = await connection.outsideAssistants(timeoutSignal(20_000));
        // What a change returned meanwhile is newer than this answer.
        if (!stopped && started === generation.current) { setView(next); setFailed(false); }
      } catch { if (!stopped && started === generation.current) setFailed(true); }
      if (!stopped) timer = setTimeout(() => void read(), poll);
    };
    void read();
    return () => { stopped = true; clearTimeout(timer); };
  }, [connection, readable, poll, revision]);

  const dialog = connecting || selected !== undefined;
  const run: Command = async (command, key) => {
    if (flight.current) return false;
    flight.current = true; setBusy(key); setError(undefined);
    try {
      const next = await connection.outsideAssistantsCommand(command);
      generation.current++;
      if (mounted.current) { setView(next); setFailed(false); }
      return true;
    } catch (cause) { if (mounted.current) setError({ text: commandError(cause), dialog }); return false; }
    finally { flight.current = false; if (mounted.current) setBusy(undefined); }
  };
  const on = view?.enabled === true, shared: Addresses = { busy, online, run, openNetwork, local: view?.addresses.find(entry => entry.way === "local")?.url };
  const detail = view?.assistants.find(entry => entry.id === selected);
  const directory = useMemo(() => bots, [bots]);
  return <AvatarProvider connection={connection} conversations={NO_CONVERSATIONS} directory={directory}><div className="outside-assistants">
    <header className="network-page-head oa-head"><h3 id={switchLabel}>{t("外部助手")}</h3><span className="oa-head-phone" aria-hidden="true">{t("允许连接")}</span>
      <span className="oa-switch"><button type="button" className="model-brand-toggle" role="switch" aria-labelledby={switchLabel} aria-checked={on} disabled={!view || !online || !!busy}
        onClick={() => void run({ action: "enable", enabled: !on }, "enable")}><span className="model-brand-toggle-track" aria-hidden="true"/></button></span></header>
    <p className="oa-lede">{t("让 Grok Bot、ChatGPT、Claude、Muse 给你的 Bot 派活、看进度、拿结果。")}</p>
    {!view && (failed ? <p className="oa-error" role="alert">{t("没能读取外部助手的设置，正在重试。")}</p> : online ? <p className="oa-loading"><BusyMark size={16}/>{t("正在读取…")}</p> : <p className="oa-loading">{t("主机离线，连上后显示。")}</p>)}
    {error && !error.dialog && <p className="oa-error" role="alert">{error.text}</p>}
    {view && on && <>
      {view.requests.length > 0 && <section aria-label={t("等你确认")}><div className="oa-group"><h4>{t("等你确认")}</h4></div>
        <ul className="oa-card">{view.requests.map(request => <li key={request.id} className="oa-row"><AssistantMark kind={request.kind}/>
          <span className="oa-row-text"><strong>{t("{0} 想连接", assistantName(request))}</strong><small>{t("网页上的数字是 {0} 吗？", spaced(request.code))}</small></span>
          <span className="oa-row-actions"><button type="button" className="oa-button primary" disabled={!online} onClick={() => showAssistantRequest(connection, request.id)}>{t("确认")}</button></span></li>)}</ul></section>}
      <section aria-label={t("连接地址")}><div className="oa-group"><h4>{t("连接地址")}</h4><small>{t("Muse 只支持带域名的网址，端口要是 443")}</small></div>
        <ul className="oa-card">{view.addresses.map((address, index) => <AddressRow key={address.way === "own" ? "own" : `${address.way}:${index}`} address={address} {...shared}/>)}</ul></section>
      <section aria-label={t("已连接的助手")}><div className="oa-group"><h4>{t("已连接的助手")}</h4>
        <button type="button" className="oa-button primary" onClick={() => { setError(undefined); setConnecting(true); }}><Plus size={15} aria-hidden="true"/>{t("连接助手")}</button></div>
        {view.assistants.length ? <ul className="oa-card">{view.assistants.map(assistant => <li key={assistant.id}><button type="button" className="oa-row" onClick={() => { setError(undefined); setSelected(assistant.id); }}>
          <AssistantMark kind={assistant.kind}/>
          <span className="oa-row-text"><strong>{assistantName(assistant)}<span className="oa-pill">{levelName(assistant.level)}</span></strong>
            <small>{assistant.lastUsedAt ? `${since(assistant.lastUsedAt)} · ${lastAction(assistant.lastTool ?? "")}` : t("已连接，还没用过")}</small></span>
          <BotFaces assistant={assistant} bots={bots}/><ChevronRight size={16} aria-hidden="true"/></button></li>)}</ul>
          : <p className="oa-empty">{t("还没有助手。点「连接助手」，按步骤接上。")}</p>}</section>
    </>}
    {connecting && view && on && <ConnectDialog view={view} error={error?.dialog ? error.text : ""} close={() => { setConnecting(false); setError(undefined); }} {...shared}
      openNetwork={undefined}/>}
    {detail && <AssistantDialog key={detail.id} assistant={detail} bots={bots} busy={busy} online={online} error={error?.dialog ? error.text : ""} run={run} close={() => { setSelected(undefined); setError(undefined); }}/>}
  </div></AvatarProvider>;
}
