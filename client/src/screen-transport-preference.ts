import type { ScreenPerformanceSnapshot, ScreenRouteKind, ScreenUdpStatus } from "../../src/client-protocol/screen-metrics.js";
import { t } from "./i18n.js";

export type ScreenTransportPreference = "auto" | "udp" | "tcp";
export const SCREEN_TRANSPORT_PREFERENCES: readonly ScreenTransportPreference[] = ["auto", "udp", "tcp"];
export const DEFAULT_SCREEN_TRANSPORT_PREFERENCE: ScreenTransportPreference = "auto";
export const SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY = "tarobird.screen.transportPreference.v1";

const MAX_STORED_HOSTS = 128;

export const AUTO_QUALITY_WINDOW_MS = 2_000;
export const AUTO_QUALITY_MIN_SAMPLES = 3;
export const AUTO_QUALITY_PROBE_WAIT_MS = 1_500;
export const AUTO_QUALITY_STATIC_FPS_MAX = 2;
export const AUTO_QUALITY_DEGRADE_GRACE_MS = 2_500;
export const AUTO_QUALITY_RETRY_COOLDOWN_MS = 15_000;

export type ScreenTransportStorage = Pick<Storage, "getItem" | "setItem">;

export type ScreenRtcProgressKind =
  | "not_negotiated"
  | "waiting"
  | "trying"
  | "relay_unavailable"
  | "signaling"
  | "ice"
  | "dtls"
  | "media";

export type HostUdpUnavailableReason = "host_update_required" | "host_udp_disabled";

export type ScreenUdpAvailability =
  | { available: true; pending?: boolean }
  | { available: false; reason: HostUdpUnavailableReason };

export type ScreenTransportQualityStatus = "idle" | "measuring" | "met" | "below_tcp";

export type TransportQualitySnapshot = {
  fps: number;
  p50LatencyMs: number | null;
  sampleCount: number;
  spanMs: number;
};

export type ScreenTransportQualityReport = {
  status: ScreenTransportQualityStatus;
  tcpFps?: number;
  tcpP50LatencyMs?: number | null;
  udpFps?: number;
  udpP50LatencyMs?: number | null;
};

type QualitySample = { at: number; latencyMs: number | null };

/** Rolling sliding-window sampler measuring rendered FPS and median (p50) latency
 * within a single Remote Screen viewing session for the #747 Auto upgrade gate. */
export class TransportQualityWindow {
  private readonly samples: QualitySample[] = [];
  private readonly windowMs: number;
  private readonly maxSamples: number;

  constructor(windowMs = AUTO_QUALITY_WINDOW_MS, maxSamples = 120) {
    this.windowMs = windowMs;
    this.maxSamples = maxSamples;
  }

  record(nowMs: number, latencyMs?: number | null): void {
    if (!Number.isFinite(nowMs)) return;
    const validLatency = latencyMs !== undefined && latencyMs !== null && Number.isFinite(latencyMs) && latencyMs >= 0 && latencyMs <= 30_000
      ? Math.round(latencyMs)
      : null;
    this.samples.push({ at: nowMs, latencyMs: validLatency });
    if (this.samples.length > this.maxSamples) this.samples.shift();
    this.prune(nowMs);
  }

  reset(): void {
    this.samples.length = 0;
  }

  private prune(nowMs: number): void {
    const cutoff = nowMs - this.windowMs;
    while (this.samples.length > 0 && this.samples[0]!.at < cutoff) {
      this.samples.shift();
    }
  }

  snapshot(nowMs: number): TransportQualitySnapshot {
    this.prune(nowMs);
    const sampleCount = this.samples.length;
    if (sampleCount === 0) {
      return { fps: 0, p50LatencyMs: null, sampleCount: 0, spanMs: 0 };
    }
    const firstAt = this.samples[0]!.at;
    const lastAt = this.samples[sampleCount - 1]!.at;
    const spanMs = Math.max(0, lastAt - firstAt);
    const fps = sampleCount >= 2 && spanMs >= 50
      ? Math.max(1, Math.round(((sampleCount - 1) * 1000) / spanMs))
      : sampleCount;
    const latencies = this.samples
      .map(s => s.latencyMs)
      .filter((v): v is number => v !== null)
      .sort((a, b) => a - b);
    const p50LatencyMs = latencies.length > 0
      ? latencies[Math.floor((latencies.length - 1) / 2)]!
      : null;
    return { fps, p50LatencyMs, sampleCount, spanMs };
  }
}

/** #747 Auto mode quality gate: within the same viewing session, Auto mode only
 * upgrades to UDP when UDP FPS >= TCP FPS and UDP p50 latency <= TCP p50 latency.
 * When both streams are static (<= 2 fps), latency decides so idle desktops do
 * not get penalized by low keepalive cadence. */
export function evaluateAutoUdpQuality(
  tcp: TransportQualitySnapshot,
  udp: TransportQualitySnapshot,
): { met: boolean; report: ScreenTransportQualityReport } {
  const latencyOk = tcp.p50LatencyMs === null || udp.p50LatencyMs === null
    ? true
    : udp.p50LatencyMs <= tcp.p50LatencyMs;
  const bothStatic = tcp.fps <= AUTO_QUALITY_STATIC_FPS_MAX && udp.fps <= AUTO_QUALITY_STATIC_FPS_MAX;
  const fpsOk = bothStatic || udp.fps >= tcp.fps;
  const met = udp.sampleCount > 0 && fpsOk && latencyOk;
  return {
    met,
    report: {
      status: met ? "met" : "below_tcp",
      tcpFps: tcp.fps,
      tcpP50LatencyMs: tcp.p50LatencyMs,
      udpFps: udp.fps,
      udpP50LatencyMs: udp.p50LatencyMs,
    },
  };
}

export type ScreenTransportLiveState =
  | "udp_connected"
  | "udp_connecting"
  | "udp_unavailable"
  | "udp_failed"
  | "tcp_forced"
  | "tcp_active"
  | "idle";

export type ScreenTransportUdpIssue =
  | HostUdpUnavailableReason
  | "quality_below_tcp"
  | "paused_for_control"
  | "not_negotiated"
  | "hd_not_negotiated"
  | "hd_decoder_unavailable"
  | "relay_unavailable"
  | "signaling"
  | "ice"
  | "dtls"
  | "media";

export type EffectiveScreenTransport = {
  /** Whether the viewer should attempt or maintain WebRTC UDP for this session. */
  allowRtc: boolean;
  /** Effective transport mode after applying Host UDP permission/availability. */
  effectiveMode: ScreenTransportPreference;
  /** Live status classification for toolbar chip indicator and popover badge. */
  liveState: ScreenTransportLiveState;
  /** Whether to surface an explicit notice explaining why UDP mode is on TCP. */
  showUdpNotice: boolean;
  /** Specific reason UDP is not active right now, when relevant. */
  udpIssue?: ScreenTransportUdpIssue;
};

export function isScreenTransportPreference(value: unknown): value is ScreenTransportPreference {
  return value === "auto" || value === "udp" || value === "tcp";
}

export function normalizeScreenTransportPreference(value: unknown): ScreenTransportPreference {
  return isScreenTransportPreference(value) ? value : DEFAULT_SCREEN_TRANSPORT_PREFERENCE;
}

function defaultStorage(): ScreenTransportStorage | null {
  try {
    return typeof localStorage !== "undefined" ? localStorage : null;
  } catch {
    return null;
  }
}

function parseStoredMap(raw: string | null): Record<string, ScreenTransportPreference> {
  if (!raw) return {};
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, ScreenTransportPreference> = {};
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (key && isScreenTransportPreference(value)) out[key] = value;
    }
    return out;
  } catch {
    return {};
  }
}

export function readScreenTransportPreference(
  hostKey?: string | null,
  storage?: Pick<Storage, "getItem"> | null,
): ScreenTransportPreference {
  const normalizedHost = hostKey?.trim();
  if (!normalizedHost) return DEFAULT_SCREEN_TRANSPORT_PREFERENCE;
  const store = storage === undefined ? defaultStorage() : storage;
  if (!store) return DEFAULT_SCREEN_TRANSPORT_PREFERENCE;
  try {
    const map = parseStoredMap(store.getItem(SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY));
    return normalizeScreenTransportPreference(map[normalizedHost]);
  } catch {
    return DEFAULT_SCREEN_TRANSPORT_PREFERENCE;
  }
}

export function writeScreenTransportPreference(
  hostKey: string | null | undefined,
  preference: ScreenTransportPreference,
  storage?: ScreenTransportStorage | null,
): void {
  const normalizedHost = hostKey?.trim();
  if (!normalizedHost) return;
  const store = storage === undefined ? defaultStorage() : storage;
  if (!store) return;
  const normalizedPref = normalizeScreenTransportPreference(preference);
  try {
    const map = parseStoredMap(store.getItem(SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY));
    delete map[normalizedHost];
    map[normalizedHost] = normalizedPref;
    const keys = Object.keys(map);
    if (keys.length > MAX_STORED_HOSTS) {
      for (const staleKey of keys.slice(0, keys.length - MAX_STORED_HOSTS)) {
        delete map[staleKey];
      }
    }
    store.setItem(SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY, JSON.stringify(map));
  } catch {
    // Ignore storage quota or private-mode restrictions.
  }
}

export function resolveHostUdpAvailability(input: {
  hostUdpBoostAvailable?: boolean;
  status?: { udpStatus?: ScreenUdpStatus };
}): ScreenUdpAvailability {
  if (input.hostUdpBoostAvailable === false) {
    return { available: false, reason: "host_update_required" };
  }
  if (input.status) {
    if (input.status.udpStatus?.enabled === true) return { available: true };
    return { available: false, reason: "host_udp_disabled" };
  }
  if (input.hostUdpBoostAvailable === true) {
    return { available: true };
  }
  return { available: true, pending: true };
}

function resolveRtcIssue(input: {
  rtcProgress?: ScreenRtcProgressKind;
  rtcHdDecoderUnavailable?: boolean;
  hdQuality?: boolean;
}): ScreenTransportUdpIssue | undefined {
  if (input.rtcHdDecoderUnavailable) return "hd_decoder_unavailable";
  if (input.rtcProgress === "not_negotiated") {
    return input.hdQuality ? "hd_not_negotiated" : "not_negotiated";
  }
  if (
    input.rtcProgress === "relay_unavailable"
    || input.rtcProgress === "signaling"
    || input.rtcProgress === "ice"
    || input.rtcProgress === "dtls"
    || input.rtcProgress === "media"
  ) {
    return input.rtcProgress;
  }
  return undefined;
}

export function resolveEffectiveScreenTransport(input: {
  preference: ScreenTransportPreference;
  hostUdpAvailability: ScreenUdpAvailability;
  sessionState: string;
  udpConnected: boolean;
  rtcProgress?: ScreenRtcProgressKind;
  rtcAttemptActive?: boolean;
  controllingOnTcp?: boolean;
  rtcHdDecoderUnavailable?: boolean;
  hdQuality?: boolean;
  transportQuality?: ScreenTransportQualityReport;
}): EffectiveScreenTransport {
  const { preference, hostUdpAvailability, sessionState, udpConnected, rtcProgress, transportQuality } = input;
  const closed = sessionState === "closed";

  if (preference === "tcp") {
    return {
      allowRtc: false,
      effectiveMode: "tcp",
      liveState: closed ? "idle" : "tcp_forced",
      showUdpNotice: false,
    };
  }

  if (!hostUdpAvailability.available) {
    if (preference === "udp") {
      return {
        allowRtc: false,
        effectiveMode: "tcp",
        liveState: "udp_unavailable",
        showUdpNotice: !closed,
        udpIssue: hostUdpAvailability.reason,
      };
    }
    return {
      allowRtc: false,
      effectiveMode: "auto",
      liveState: closed ? "idle" : "tcp_active",
      showUdpNotice: false,
      udpIssue: hostUdpAvailability.reason,
    };
  }

  if (closed) {
    return {
      allowRtc: true,
      effectiveMode: preference,
      liveState: "idle",
      showUdpNotice: false,
    };
  }

  if (udpConnected) {
    return {
      allowRtc: true,
      effectiveMode: preference,
      liveState: "udp_connected",
      showUdpNotice: false,
    };
  }

  const issue = resolveRtcIssue(input);
  const rtcConnecting = rtcProgress === "trying" || input.rtcAttemptActive === true || transportQuality?.status === "measuring";
  const controllingOnTcp = !rtcConnecting && (
    input.controllingOnTcp === true
    || (input.controllingOnTcp === undefined && sessionState === "controlling")
  );

  if (preference === "udp") {
    if (issue) {
      return {
        allowRtc: true,
        effectiveMode: "udp",
        liveState: "udp_failed",
        showUdpNotice: true,
        udpIssue: issue,
      };
    }
    if (controllingOnTcp) {
      return {
        allowRtc: true,
        effectiveMode: "udp",
        liveState: "tcp_active",
        showUdpNotice: true,
        udpIssue: "paused_for_control",
      };
    }
    if (rtcConnecting || sessionState === "connecting" || (rtcProgress === "waiting" && input.rtcAttemptActive !== false)) {
      return {
        allowRtc: true,
        effectiveMode: "udp",
        liveState: "udp_connecting",
        showUdpNotice: false,
      };
    }
    return {
      allowRtc: true,
      effectiveMode: "udp",
      liveState: "tcp_active",
      showUdpNotice: false,
    };
  }

  if (transportQuality?.status === "below_tcp" && !rtcConnecting) {
    return {
      allowRtc: true,
      effectiveMode: "auto",
      liveState: "tcp_active",
      showUdpNotice: false,
      udpIssue: "quality_below_tcp",
    };
  }

  if (rtcConnecting && !issue) {
    return {
      allowRtc: true,
      effectiveMode: "auto",
      liveState: "udp_connecting",
      showUdpNotice: false,
    };
  }

  return {
    allowRtc: true,
    effectiveMode: "auto",
    liveState: "tcp_active",
    showUdpNotice: false,
    ...(issue ? { udpIssue: issue } : {}),
  };
}

export function isUdpRoute(route: ScreenRouteKind): boolean {
  return route.startsWith("udp_");
}

export function transportRouteDetailLabel(route: ScreenRouteKind): string {
  switch (route) {
    case "udp_lan_direct": return t("局域网直连");
    case "udp_tailscale_direct": return t("Tailscale 直连");
    case "udp_p2p": return t("P2P 直连");
    case "udp_vps_relay": return t("VPS 中转");
    case "udp_direct": return t("UDP 直连");
    case "udp_connected": return t("UDP 已连通");
    case "tcp_lan_direct": return t("TCP · 局域网直连");
    case "tcp_tailscale": return t("TCP · Tailscale");
    case "tcp_vps_relay": return t("TCP · VPS 中转");
    default: return t("TCP（默认）");
  }
}

function compactUdpTriggerBadge(route: ScreenRouteKind): string {
  switch (route) {
    case "udp_vps_relay": return t("UDP 中转");
    case "udp_lan_direct":
    case "udp_tailscale_direct":
    case "udp_p2p":
    case "udp_direct":
      return t("UDP 直连");
    default:
      return "UDP";
  }
}

export function transportStatusBadgeLabel(input: {
  preference: ScreenTransportPreference;
  behavior: EffectiveScreenTransport;
  route: ScreenRouteKind;
  transportQuality?: ScreenTransportQualityReport;
}): string {
  const { preference, behavior, route, transportQuality } = input;
  if (behavior.liveState === "idle") {
    if (preference === "tcp") return "TCP";
    if (preference === "udp") return "UDP";
    return t("自动");
  }
  if (preference === "tcp") return "TCP";
  if (behavior.liveState === "udp_unavailable") return t("UDP 不可用");
  if (behavior.liveState === "udp_connecting") {
    return transportQuality?.status === "measuring" ? t("UDP 评估中…") : t("UDP 连接中…");
  }
  if (behavior.liveState === "udp_failed") return t("UDP 未连通");
  if (behavior.liveState === "udp_connected") {
    return compactUdpTriggerBadge(route);
  }
  return preference === "auto" ? t("自动 · TCP") : "TCP";
}

export function transportHeaderPillLabel(input: {
  preference: ScreenTransportPreference;
  behavior: EffectiveScreenTransport;
  route: ScreenRouteKind;
  transportQuality?: ScreenTransportQualityReport;
}): string {
  const { behavior, route, transportQuality } = input;
  if (behavior.liveState === "idle") return t("尚未连接");
  if (behavior.liveState === "udp_connected") {
    return route === "udp_vps_relay" ? t("已连通 UDP · 中转") : t("已连通 UDP · 直连");
  }
  if (behavior.liveState === "udp_connecting") {
    return transportQuality?.status === "measuring" ? t("正在评估 UDP…") : t("正在连接 UDP…");
  }
  if (behavior.liveState === "udp_unavailable") return t("主机未开 UDP");
  if (behavior.liveState === "udp_failed") return t("UDP 未连通 · 当前 TCP");
  if (behavior.liveState === "tcp_forced") return t("已选 TCP");
  if (behavior.udpIssue === "quality_below_tcp") return t("留守 TCP");
  return t("当前走 TCP");
}

export type TransportPathSummary = {
  pathText: string;
  qualityText: string;
  qualityTone: "ok" | "warn" | "muted";
  metricsDetail?: string;
};

/** Builds the Scheme C "当前路径：… · 质量达标" summary line without over-promising
 * when UDP is still measuring, failed quality threshold, or running on TCP. */
export function transportCurrentPathSummary(input: {
  preference: ScreenTransportPreference;
  behavior: EffectiveScreenTransport;
  route: ScreenRouteKind;
  inputTransport?: ScreenPerformanceSnapshot["inputTransport"];
  transportQuality?: ScreenTransportQualityReport;
}): TransportPathSummary {
  const { preference, behavior, route, inputTransport, transportQuality } = input;
  const routeName = transportRouteDetailLabel(route);
  const pathCore = behavior.liveState === "udp_connected" && inputTransport === "udp_datachannel"
    ? t("{0}（输入走 DataChannel）", routeName)
    : routeName;
  const pathText = behavior.liveState === "idle"
    ? t("当前路径：尚未连接")
    : t("当前路径：{0}", pathCore);

  const metricsDetail = transportQuality
    && transportQuality.udpFps !== undefined
    && transportQuality.tcpFps !== undefined
    && transportQuality.udpP50LatencyMs !== undefined && transportQuality.udpP50LatencyMs !== null
    && transportQuality.tcpP50LatencyMs !== undefined && transportQuality.tcpP50LatencyMs !== null
    ? t("UDP {0} fps / {1} ms · TCP {2} fps / {3} ms", transportQuality.udpFps, transportQuality.udpP50LatencyMs, transportQuality.tcpFps, transportQuality.tcpP50LatencyMs)
    : undefined;

  if (behavior.liveState === "idle") {
    return { pathText, qualityText: t("连接后生效"), qualityTone: "muted" };
  }
  if (behavior.liveState === "udp_connected") {
    return { pathText, qualityText: t("质量达标"), qualityTone: "ok", ...(metricsDetail ? { metricsDetail } : {}) };
  }
  if (preference === "tcp") {
    return { pathText, qualityText: t("已选 TCP"), qualityTone: "muted" };
  }
  if (behavior.udpIssue === "quality_below_tcp") {
    return { pathText, qualityText: t("UDP 未达标"), qualityTone: "warn", ...(metricsDetail ? { metricsDetail } : {}) };
  }
  if (behavior.liveState === "udp_connecting") {
    return {
      pathText,
      qualityText: transportQuality?.status === "measuring" ? t("正在比对帧率与延迟") : t("尝试升级 UDP"),
      qualityTone: "muted",
    };
  }
  if (behavior.liveState === "udp_unavailable" || behavior.liveState === "udp_failed") {
    return { pathText, qualityText: t("当前走 TCP"), qualityTone: "warn" };
  }
  return { pathText, qualityText: t("稳定传输"), qualityTone: "muted" };
}

export function transportPreferenceLabel(preference: ScreenTransportPreference): string {
  switch (preference) {
    case "auto": return t("自动（推荐）");
    case "udp": return t("UDP（低延迟）");
    case "tcp": return t("TCP（稳定）");
  }
}

export function transportUdpUnavailableReasonLabel(reason: HostUdpUnavailableReason): string {
  return reason === "host_update_required"
    ? t("此主机需要更新后才能开启 UDP 传输")
    : t("此主机未开启 UDP 传输");
}

export function transportUdpNoticeLabel(issue?: ScreenTransportUdpIssue): string {
  switch (issue) {
    case "host_update_required":
      return t("已选择 UDP（低延迟），但此主机需要更新后才能开启 UDP 传输，当前暂由 TCP 保持画面。");
    case "host_udp_disabled":
      return t("已选择 UDP（低延迟），但此主机未开启 UDP 传输，当前暂由 TCP 保持画面。");
    case "quality_below_tcp":
      return t("UDP 帧率或延迟未优于当前 TCP，自动模式已保留在 TCP。");
    case "paused_for_control":
      return t("已选择 UDP（低延迟），但本轮控制当前使用 TCP，可随时重试 UDP。");
    case "relay_unavailable":
      return t("已选择 UDP（低延迟），但 VPS 未提供本次会话的 UDP 中继，当前暂由 TCP 保持画面。");
    case "hd_decoder_unavailable":
      return t("已选择 UDP（低延迟），但此查看端未确认当前尺寸的高清 UDP 解码，当前暂由 TCP 保持画面。");
    case "hd_not_negotiated":
      return t("已选择 UDP（低延迟），但本次会话未协商高清 UDP，当前暂由 TCP 保持画面。");
    case "not_negotiated":
      return t("已选择 UDP（低延迟），但本次会话未协商 UDP，当前暂由 TCP 保持画面。");
    case "signaling":
      return t("已选择 UDP（低延迟），但 UDP 信令未完成，当前暂由 TCP 保持画面。");
    case "ice":
      return t("已选择 UDP（低延迟），但 UDP 未建立可用的 ICE 链路，当前暂由 TCP 保持画面。");
    case "dtls":
      return t("已选择 UDP（低延迟），但 UDP 的 DTLS 握手未完成，当前暂由 TCP 保持画面。");
    case "media":
    default:
      return t("已选择 UDP（低延迟），但 UDP 未持续收到可验证的画面，当前暂由 TCP 保持画面。");
  }
}

/** Footer help under the Scheme C selector. Only a session that negotiated
 * control-safe switching (`rtcHandover`) may promise that switching keeps control. */
export function transportSwitchHelpLabel(controlSafe: boolean): string {
  return controlSafe
    ? t("切换立即生效，保持控制不断开 · 按本机+主机记住")
    : t("控制中切换可能会停止控制，需要重新开始控制；按设备与主机记住选择。");
}

export function canRetryUdpIssue(issue?: ScreenTransportUdpIssue): boolean {
  return issue === "paused_for_control"
    || issue === "quality_below_tcp"
    || issue === "relay_unavailable"
    || issue === "signaling"
    || issue === "ice"
    || issue === "dtls"
    || issue === "media";
}

export type ScreenTransportOptionDescriptor = {
  value: ScreenTransportPreference;
  label: string;
  description: string;
  disabled: boolean;
  unavailableTag?: string;
};

export function transportOptionDescriptors(
  hostUdpAvailability: ScreenUdpAvailability,
): ScreenTransportOptionDescriptor[] {
  return [
    {
      value: "auto",
      label: t("自动（推荐）"),
      description: t("UDP 帧率与延迟达标时自动升级，不达标则留在 TCP"),
      disabled: false,
    },
    {
      value: "udp",
      label: t("UDP（低延迟）"),
      description: hostUdpAvailability.available
        ? t("优先使用 UDP 直连/中转；网络中断时平滑交接回 TCP")
        : transportUdpUnavailableReasonLabel(hostUdpAvailability.reason),
      disabled: !hostUdpAvailability.available,
      ...(!hostUdpAvailability.available ? { unavailableTag: t("不可用") } : {}),
    },
    {
      value: "tcp",
      label: t("TCP（稳定）"),
      description: t("仅走 TCP 通道，避免 UDP 抖动或企业网络限制"),
      disabled: false,
    },
  ];
}
