import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { Check, Circle, Copy, Server, TriangleAlert } from "lucide-react";
import { ownRelayAddress, type OwnRelayCommand, type OwnRelayProblem, type OwnRelayStep, type OwnRelayView } from "../../src/client-protocol/own-relay.js";
import type { HubConnection } from "./connection.js";
import { BusyMark } from "./BusyMark.js";
import { writeClipboardText } from "./clipboard-write.js";
import { openDesktopUrl } from "./desktop-bridge.js";
import { getLocale, t, useLocale } from "./i18n.js";
import { RelayDiagram } from "./RelayDiagram.js";

const STEPS: OwnRelayStep[] = ["server", "certificate", "connecting", "ready"];
const terms = "https://letsencrypt.org/repository/";

function problemText(problem: OwnRelayProblem, ports: { public: number; tunnel: number }): string {
  switch (problem) {
    case "certificate_failed": return t("证书没有申请成功。请确认服务器的 TCP 80 对外开放，然后在服务器上再运行一次这行命令。");
    case "certificate_limited": return t("这个地址近期申请的证书太多，签发机构暂时不再签发。服务器会自动重试，不用再操作。");
    case "tunnel_closed": return t("服务器的 TCP {0} 没有正常回应。请在服务器上再运行一次这行命令。", ports.tunnel);
    case "public_closed": return t("服务器的 TCP {0} 没有正常回应。请在服务器上再运行一次这行命令。", ports.public);
    case "not_saved": return t("服务器已接通，但没能把地址告诉你的设备。");
    case "wrong_server": return t("TCP {0} 上回应的不是这台电脑。请确认填写的是自己的服务器。", ports.public);
  }
}

const portList = (ports: readonly number[]) => ports.join(getLocale() === "en" ? ", " : "、");

/** The relay on the owner's own server: enter its address, run one line there,
 * and the Host does the rest, also while this page is closed. */
export function OwnRelay({ connection, saved, busyChange, urlChange, sharing, toggleShare }: {
  connection: HubConnection; saved: readonly string[];
  busyChange: (busy: boolean) => void; /** Its address on the list, "" for none, undefined until that is known. */ urlChange: (url?: string) => void; sharing: boolean; toggleShare: () => void;
}) {
  useLocale();
  const [view, setView] = useState<OwnRelayView>(), [checked, setChecked] = useState(false);
  const [input, setInput] = useState(""), [error, setError] = useState("");
  const [busy, setBusy] = useState(false), [copied, setCopied] = useState(false), [removing, setRemoving] = useState(false), [showLine, setShowLine] = useState(false);
  const field = useId(), mounted = useRef(true), known = useRef(saved); known.current = saved;
  const relay = view?.relay, address = ownRelayAddress(input), online = connection.state.status === "online";
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, [connection]);
  useLayoutEffect(() => { busyChange(busy); return () => busyChange(false); }, [busy, busyChange]);
  // The Host works on its own. The page only looks how far it is.
  const waiting = !!relay && relay.step !== "ready";
  useEffect(() => {
    if (!online || busy) return;
    let active = true, timer: ReturnType<typeof setTimeout>;
    const look = async () => {
      try {
        const next = await connection.ownRelay(); if (!active) return;
        setView(next);
        // The Host just put the address on the list of the devices.
        if (next.relay?.step === "ready" && !known.current.includes(next.relay.url!)) await connection.refreshNetwork();
      } catch { /* The connection state already tells about a lost Host. */ }
      if (active) setChecked(true);
      if (active) timer = setTimeout(look, waiting ? 2_000 : 15_000);
    };
    void look();
    return () => { active = false; clearTimeout(timer); };
  }, [connection, online, waiting, busy]);
  const listed = relay?.url && saved.includes(relay.url) ? relay.url : undefined;
  useLayoutEffect(() => { urlChange(checked ? listed ?? "" : undefined); }, [checked, listed, urlChange]);
  useLayoutEffect(() => () => urlChange(undefined), [urlChange]);

  async function run(command: OwnRelayCommand) {
    if (busy) return;
    setBusy(true); setError(""); setCopied(false); setRemoving(false); setShowLine(false);
    try {
      const next = await connection.ownRelayCommand(command);
      if (listed) await connection.refreshNetwork().catch(() => undefined);
      if (mounted.current) { setView(next); setInput(""); }
    } catch { if (mounted.current) setError(t("没有完成，请重试。")); }
    finally { if (mounted.current) setBusy(false); }
  }
  async function copy(line: string) {
    setError("");
    try { await writeClipboardText(line); if (mounted.current) setCopied(true); }
    catch { if (mounted.current) setError(t("复制失败，请重试。")); }
  }
  async function openTerms() {
    try { await openDesktopUrl(terms); } catch { setError(t("无法打开网页，请重试。")); }
  }

  if (!view) return null;
  const alert = error && <p role="alert" className="error-text">{error}</p>;
  if (!relay) return <div className="relay-card own-relay">
    <div className="relay-banner">
      <div><strong>{t("用自己的服务器")}</strong><p>{t("填上服务器的 IP，在服务器上运行一行命令，其余自动完成。")}</p></div>
      <RelayDiagram/>
    </div>
    <form className="relay-tools" onSubmit={event => { event.preventDefault(); if (address) void run({ action: "prepare", address }); }}>
      <div className="own-relay-address"><label htmlFor={field}>{t("服务器的公网 IP 或域名")}</label>
        <div className="relay-row"><input id={field} value={input} onChange={event => { setInput(event.target.value); setError(""); }} placeholder="203.0.113.7" inputMode="url" autoCapitalize="off" autoCorrect="off" spellCheck={false} disabled={busy}/>
          <button type="submit" className="primary" disabled={!address || busy || !online}>{busy ? t("正在准备…") : t("下一步")}</button></div>
      </div>
      {input.trim() && !address && <p>{t("请填写公网 IPv4 地址或域名，不能是局域网地址。")}</p>}
      {alert}
      <p>{t("需要一台 Linux 服务器。HTTPS 证书由 Let’s Encrypt 免费签发并自动续期，继续即表示接受")}<button type="button" className="relay-link" onClick={() => void openTerms()}>{t("它的条款")}</button></p>
    </form>
  </div>;

  const at = STEPS.indexOf(relay.step), ready = relay.step === "ready";
  // It worked before: the App or the server just started, or the way is cut.
  const again = !!listed && !ready, quiet = again && relay.step === "connecting" && !relay.problem && !relay.blocked;
  const rows = [
    [t("服务器"), t("等你运行命令"), t("中转程序已在运行")],
    [t("证书"), t("正在申请，通常不到一分钟"), t("已签发，会自动续期")],
    [t("连接"), t("正在连接并从外面检查"), t("手机在外面可以连回这台电脑")],
  ] as const;
  return <div className="relay-card own-relay">
    <div className="own-relay-head"><Server size={19}/><span><strong>{listed ? new URL(listed).host : relay.address}</strong><small>{ready ? t("自己的服务器 · 已接通") : again ? t("自己的服务器 · 正在重新连接") : t("自己的服务器 · 设置中")}</small></span>
      {!!listed && <button type="button" className="relay-link" onClick={toggleShare}>{sharing ? t("收起连接码") : t("连接码")}</button>}
      {(ready || quiet) && !showLine && <button type="button" className="relay-link" onClick={() => setShowLine(true)}>{t("更新")}</button>}
      {!removing && <button type="button" className="relay-link" disabled={busy} onClick={() => setRemoving(true)}>{ready || again ? t("移除") : t("换一台")}</button>}
    </div>
    {removing && <div className="own-relay-ask" role="group"><p>{ready || again ? t("移除后，手机不能再经过这台服务器连接。服务器上的程序需要你自己删除。") : t("放弃这台服务器，重新填写地址？")}</p>
      <div className="relay-actions"><button type="button" className="secondary" onClick={() => setRemoving(false)}>{t("取消")}</button><button type="button" className="primary" disabled={busy} onClick={() => void run({ action: "remove" })}>{ready || again ? t("移除") : t("重新填写")}</button></div>
    </div>}
    {(!ready && !quiet || showLine) && <div className="relay-tools">
      <p className="own-relay-lead">{ready || again ? t("在服务器上再运行一次，就会更新到最新版。设置和地址不变。") : t("在服务器上运行这行命令：")}</p>
      <div className="own-relay-line"><code>{relay.line}</code><button type="button" className="primary" onClick={() => void copy(relay.line)}>{copied ? <Check size={15}/> : <Copy size={15}/>}{copied ? t("已复制") : t("复制")}</button></div>
      {!ready && <p>{relay.ports.public !== 8443 && t("这台服务器已经接了别的电脑，这台要用新的端口。")}{t("在云服务商的防火墙放行 TCP {0}。", portList([80, relay.ports.public, relay.ports.tunnel]))}{t("这行命令只给自己的服务器用，不要发给别人。")}</p>}
      {!ready && relay.blocked && <p className="own-relay-blocked" role="alert"><TriangleAlert size={16}/><span>{relay.blocked.length > 2
        ? t("现在 TCP {0} 都连不上。请检查 IP 是否填对，再到云服务商的防火墙放行。放行后会自动继续。", portList(relay.blocked))
        : t("现在连不上 TCP {0}，应该是云服务商的防火墙还没放行。放行后会自动继续。", portList(relay.blocked))}</span></p>}
    </div>}
    {!ready && !quiet && <ol className="own-relay-steps" role="status">{rows.map(([name, now, done], index) => {
      const current = index === at, passed = index < at, stuck = current && relay.problem;
      return <li key={name} className={passed ? "done" : current ? "now" : ""}>
        {passed ? <Check size={16}/> : current && !stuck ? <BusyMark size={16}/> : <Circle size={16}/>}
        <strong>{name}</strong><span>{passed ? done : stuck ? problemText(relay.problem!, relay.ports) : current ? now : ""}</span>
      </li>;
    })}</ol>}
    {ready && !removing && !showLine && <p className="own-relay-ready"><Check size={16}/>{t("手机在外面可以连回这台电脑。证书会自动续期。")}</p>}
    {quiet && !removing && !showLine && <p className="own-relay-ready"><BusyMark size={16}/>{t("正在连接并从外面检查")}</p>}
    {alert}
  </div>;
}
