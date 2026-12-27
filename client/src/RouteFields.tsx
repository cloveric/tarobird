import { ArrowDown, ArrowUp, Cloud, Plus, Trash2 } from "lucide-react";
import { isRelayRoute, MAX_DIRECT_ROUTES, MAX_VPS_ROUTES, type Route, type RouteHealth, type Deployment } from "../../src/client-protocol/routes.js";
import { useState } from "react";
import { isDesktop, openDesktopUrl } from "./desktop-bridge.js";
import { relayLinks, relaySetupPrompt } from "./relay-setup.js";
import { CodeBlock } from "./CodeBlock.js";
import { t, useLocale } from "./i18n.js";
import { isPrivateLanHost, routeHealthStatusLabel } from "./route-diagnostics.js";

export function routeTitle(route: Route, routes: readonly Route[], deployment?: Deployment): string {
  if (route.label) return route.label;
  if (route.name === "Direct") return t("主机直连");
  if (route.name === "Tailscale") return "Tailscale";
  if (route.name === "Cloudflare") {
    const cfRoutes = routes.filter((r) => r.name === "Cloudflare");
    const index = cfRoutes.findIndex((r) => r.url === route.url);
    return cfRoutes.length > 1 ? t("Cloudflare 隧道 {0}", index + 1) : "Cloudflare Tunnel";
  }
  const index = routes.filter((r) => r.name === "VPS").findIndex((r) => r.url === route.url);
  return t("中转 {0}", index + 1);
}
/** An address inside the local network; a direct one can also be public or loopback. */
export const privateLanRoute = (route: Route) => { try { return isPrivateLanHost(new URL(route.url).hostname); } catch { return false; } };
/** The route in use, named like its row on the computer's page. */
export function connectedRouteTitle(route: Route, routes: readonly Route[], deployment?: Deployment): string {
  if (!route.label && route.name === "Direct" && privateLanRoute(route)) return t("局域网");
  if (!route.label && route.name === "VPS" && routes.filter(value => value.name === "VPS").length < 2) return t("自己的服务器");
  if (!route.label && route.name === "Cloudflare" && routes.filter(value => value.name === "Cloudflare").length < 2) return t("Cloudflare 隧道");
  return routeTitle(route, routes, deployment);
}
export function RelaySetupNote() {
  const locale = useLocale();
  const [linkFailed, setLinkFailed] = useState(false);
  const prompt = [
    relaySetupPrompt(),
    t("新建中转前，请让我明确选择「仅 TCP（默认）」或「TCP + 实验性屏幕 UDP」，等我确认再部署。仅 TCP 也可照常连接和传屏。已有中转沿用现有设置。选择 UDP 时，只在共享隧道端口额外放行 IPv4 UDP（含云安全组）。各主机的 HTTPS 入口和原隧道继续用 TCP。"),
    t("升级时保留此主机原有的 HTTPS 地址、端口、证书和配对。查看设备只使用同一 HTTPS 地址，无需填写 UDP 端口。仅由服务器管理员处理防火墙或云安全组。"),
    t("续签时，以现有 Hub 身份和为它选定的公网 HTTPS 入口为准，核对新证书的 SAN 与入口 IP 或域名一致，并与本机公网 TLS 私钥匹配。保留当前已签名线路和直连 CA。DHCP 或切换网络导致直连地址变化时，照常续签，不要拿初装的局域网地址卡住更新，也不要写回旧地址。"),
    t("请验证公网证书续签和加载的完整流程。若通过 HTTPS 分发公开证书链，把原下载路径保存在续签钩子可能启用的每一份 Nginx 配置模板中，并在每次模板切换后用正常 TLS 校验访问原 URL，确认能下载对应主机的证书链。若使用已核验的 SSH 分发，沿用该方式。主机加载后，从公网确认实际出示的证书与本次签发证书的 SHA-256 指纹一致、当前有效且到期时间向后推进，并核对仍是原配对主机。仅凭定时任务退出成功不能判定续期完成。"),
    t("各画质共用原有 UDP 加速复选框，默认关闭。具备相应能力的两端才会使用 UDP，包括支持高清 UDP 的 2K 和最高 3K，否则继续使用 TCP。"),
    t("请回复手机应填写的 HTTPS 入口，并分别报告中转配置结果、从哪个网络验证了 UDP 可达性、屏幕 UDP 媒体是否连通。提示我在被控电脑的「屏幕控制设置 → UDP 加速（实验性）」开启，再用获授权的设备在查看器打开「… → 性能数据覆盖层 → 当前链路」，在画面刷新时查看是否实际走 VPS UDP。未测的项目标为未验证，只有 UDP 探测回包时请只报告可达。"),
  ].join("\n\n");
  return <aside className="relay-setup-note">
    <strong>{t("多台主机共用云服务器")}</strong>
    <p>{t("可以共用一台云服务器和同一个隧道端口，但每台主机仍需自己的中转入口（各用一个端口）。")}</p>
    <p>{t("请先完成部署，再填写当前主机的入口地址。这里只保存线路，不会自动部署中转。")}</p>
    <details><summary>{t("给部署 Bot 的 VPS 中转说明")}</summary>
      {isDesktop() && <button type="button" className="text-button" onClick={() => {
        setLinkFailed(false);
        void openDesktopUrl(relayLinks(locale).project).catch(() => setLinkFailed(true));
      }}>cloveric/tarobird-relay ↗</button>}
      {linkFailed && <p role="alert">{t("无法打开项目页面，请重试。")}</p>}
      <CodeBlock language="text" text={prompt} copyLabel={t("复制 VPS 中转部署说明")}/>
    </details>
  </aside>;
}
/** The addresses of one kind; the others stay in `routes` and count towards the limit. */
export function DirectRouteFields({ routes, change, disabled = false, name }: { routes: Route[]; change: (routes: Route[]) => void; disabled?: boolean; name: "Direct" | "Tailscale" }) {
  const count = routes.filter(route => route.url.trim()).length;
  const entries = routes.map((route, index) => ({ route, index })).filter(value => value.route.name === name);
  const shown = entries.length ? entries : [{ route: { name, url: "" } as Route, index: -1 }];
  const update = (index: number, url: string) => change(index < 0 ? [...routes, { name, url }] : routes.map((route, i) => i === index ? { ...route, url } : route));
  return <div className="direct-route-groups"><fieldset className="vps-routes direct-route-group" disabled={disabled}><legend>{name === "Direct" ? t("局域网 / 主机直连") : "Tailscale"}</legend>
    <p className="route-entry-help">{name === "Direct" ? t("填写这台主机的局域网地址或可直接访问的公网 HTTPS 地址，可与 Tailscale 和中转同时保留。") : t("两台设备需连接同一个 Tailscale 网络。地址变了建议用上面的「扫码更新地址」；手动填写只适合 Tailscale 的 HTTPS 域名。")}</p>
    {shown.map(({ route, index }, position) => <div className="direct-route-entry" key={position}>
      <label>{name === "Direct" ? (position ? t("主机的其他直连地址 {0}", position + 1) : t("主机的直连地址（可选）")) : (position ? t("主机的其他 Tailscale 连接地址 {0}", position + 1) : t("主机的 Tailscale 连接地址（可选）"))}
        <input type="url" inputMode="url" autoCapitalize="none" autoCorrect="off" spellCheck={false} maxLength={2048} value={route.url}
          placeholder={name === "Direct" ? "https://192.168.1.100:8788" : "https://100.64.0.1:8788"} onChange={event => update(index, event.target.value)}/>
      </label>{entries.length > 1 && <button type="button" className="icon-button" aria-label={t("移除地址 {0}", position + 1)} onClick={() => change(routes.filter((_, i) => i !== index))}><Trash2 size={16}/></button>}
    </div>)}
    {entries.length > 0 && entries.every(value => value.route.url.trim()) && <button type="button" className="secondary" disabled={count >= MAX_DIRECT_ROUTES} onClick={() => change([...routes, { name, url: "" }])}><Plus size={16}/>{t("添加此主机的其他地址")}</button>}
  </fieldset></div>;
}
export function VpsRouteFields({ routes, change, current, health = [], disabled = false, allowCloudflare = true, only }: { /** Shows one kind; the other stays in `routes` and counts towards the limit. */ only?: "VPS" | "Cloudflare"; routes: Route[]; change: (routes: Route[]) => void; current?: string; health?: RouteHealth[]; disabled?: boolean; allowCloudflare?: boolean }) {
  const update = (index: number, patch: Partial<Route>) => change(routes.map((r, i) => i === index ? { ...r, ...patch } : r));
  const neighbour = (index: number, step: number) => { let at = index + step; while (only && routes[at] && routes[at]!.name !== only) at += step; return routes[at] ? at : -1; };
  const move = (index: number, step: number) => { const to = neighbour(index, step), next = [...routes]; if (to < 0) return; [next[index], next[to]] = [next[to]!, next[index]!]; change(next); };
  const hasCloudflare = only !== "VPS" && routes.some((r) => r.name === "Cloudflare"), shown = only ? routes.filter(route => route.name === only).length : routes.length;
  const cfTotal = routes.filter((r) => r.name === "Cloudflare").length;
  let vpsSeen = 0, cfSeen = 0;
  return <fieldset className="vps-routes" disabled={disabled}><legend>{only ? <span className="network-visually-hidden">{only === "Cloudflare" ? t("Cloudflare 隧道") : t("自己的服务器")}</span> : allowCloudflare ? t("中转与 Cloudflare 隧道（可选）") : t("中转线路（可选）")}</legend>{!only && <RelaySetupNote/>}{shown > (only ? 1 : 0) && <p className="muted">{t("顺序仅用于整理列表；实际连接会优先局域网与 Tailscale，并比较线路的稳定性与响应速度。")}</p>}
    {routes.map((route, index) => {
      const status = health.find((h) => h.url === route.url), isCf = route.name === "Cloudflare";
      const kindIndex = isCf ? cfSeen++ : vpsSeen++;
      if (only && route.name !== only) return null;
      const title = isCf ? (cfTotal > 1 ? t("Cloudflare 隧道 {0}", kindIndex + 1) : t("Cloudflare 隧道")) : t("中转 {0}", kindIndex + 1);
      return <div className="vps-route" key={index} data-route-kind={route.name}>
      <header><strong>{isCf && <Cloud size={14} aria-hidden="true"/>} {title}</strong>{current === route.url ? <small className="online-label">{t("当前使用")}</small> : status && <small>{routeHealthStatusLabel(status).label}</small>}
      <div>{(!only || shown > 1) && <><button type="button" className="icon-button" disabled={neighbour(index, -1) < 0} aria-label={isCf ? t("上移 Cloudflare 隧道 {0}", kindIndex + 1) : t("上移中转 {0}", kindIndex + 1)} onClick={() => move(index, -1)}><ArrowUp size={16}/></button><button type="button" className="icon-button" disabled={neighbour(index, 1) < 0} aria-label={isCf ? t("下移 Cloudflare 隧道 {0}", kindIndex + 1) : t("下移中转 {0}", kindIndex + 1)} onClick={() => move(index, 1)}><ArrowDown size={16}/></button></>}<button type="button" className="icon-button" aria-label={isCf ? t("移除 Cloudflare 隧道 {0}", kindIndex + 1) : t("移除中转 {0}", kindIndex + 1)} onClick={() => change(routes.filter((_, i) => i !== index))}><Trash2 size={16}/></button></div></header>
      <label>{t("名称（可选）")}<input aria-label={isCf ? t("Cloudflare 隧道 {0} 名称", kindIndex + 1) : t("中转线路 {0} 名称", kindIndex + 1)} value={route.label ?? ""} maxLength={40} placeholder={title} onChange={(e) => update(index, { label: e.target.value || undefined })}/></label>
      <label>{isCf ? t("Cloudflare Tunnel 地址") : kindIndex === 0 ? t("中转地址") : t("备用中转 {0} 地址", kindIndex)}<input type="url" inputMode="url" autoCapitalize="none" autoCorrect="off" spellCheck={false} value={route.url} maxLength={2048} placeholder={isCf ? "https://hub.example.com" : kindIndex === 0 ? "https://primary.example.com" : "https://backup.example.com"} onChange={(e) => update(index, { url: e.target.value })}/></label>
    </div>; })}
    {hasCloudflare && <p className="route-entry-help">{t("Cloudflare 免费隧道经过境外 Anycast 节点（中国大陆通常增加约 150–350 ms 延迟），且需先在主机启用并授权该域名；国内网络建议在主机启动 cloudflared 时加上 --protocol http2。远程高帧率屏幕控制建议优先使用局域网、Tailscale 或就近自建 VPS。")}</p>}
    <div className="route-add-actions">
      {only !== "Cloudflare" && <button type="button" className="secondary" disabled={routes.length >= MAX_VPS_ROUTES} onClick={() => change([...routes, { name: "VPS", url: "" }])}><Plus size={16}/>{routes.some(r => r.name === "VPS") ? t("添加备用 VPS 地址") : t("添加 VPS 中转地址")}</button>}
      {allowCloudflare && only !== "VPS" && <button type="button" className="secondary" disabled={routes.length >= MAX_VPS_ROUTES} onClick={() => change([...routes, { name: "Cloudflare", url: "" }])}><Cloud size={16}/>{t("添加 Cloudflare Tunnel 地址")}</button>}
    </div>
  </fieldset>;
}
