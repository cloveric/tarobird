import type { ScreenRouteKind, ScreenUdpStatus } from "../../src/client-protocol/screen-metrics.js";
import { t } from "./i18n.js";

export type ScreenTransportPreference = "auto" | "udp" | "tcp";
export const SCREEN_TRANSPORT_PREFERENCES: readonly ScreenTransportPreference[] = ["auto", "udp", "tcp"];
export const DEFAULT_SCREEN_TRANSPORT_PREFERENCE: ScreenTransportPreference = "auto";
export const SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY = "tarobird.screen.transportPreference.v1";

const MAX_STORED_HOSTS = 128;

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
  /** Whether to surface an explicit notice explaining why UDP-only mode is on TCP. */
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
}): EffectiveScreenTransport {
  const { preference, hostUdpAvailability, sessionState, udpConnected, rtcProgress } = input;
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
  const rtcConnecting = rtcProgress === "trying" || input.rtcAttemptActive === true;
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

export function transportRouteDetailLabel(route: ScreenRouteKind): string {
  switch (route) {
    case "udp_lan_direct": return t("UDP · 局域网直连");
    case "udp_tailscale_direct": return t("UDP · Tailscale 直连");
    case "udp_p2p": return t("UDP · P2P 直连");
    case "udp_vps_relay": return t("UDP · VPS 中转");
    case "udp_direct": return t("UDP · 直连（路径未细分）");
    case "udp_connected": return t("UDP · 已连通");
    case "tcp_lan_direct": return t("TCP · 局域网直连");
    case "tcp_tailscale": return t("TCP · Tailscale");
    case "tcp_vps_relay": return t("TCP · VPS 中转");
    default: return t("TCP（默认）");
  }
}

function compactUdpRouteBadge(route: ScreenRouteKind): string {
  switch (route) {
    case "udp_lan_direct": return t("UDP · 局域网直连");
    case "udp_tailscale_direct": return t("UDP · Tailscale 直连");
    case "udp_p2p": return t("UDP · P2P");
    case "udp_vps_relay": return t("UDP · 中转");
    case "udp_direct": return t("UDP · 直连");
    default: return t("UDP · 已连通");
  }
}

export function transportStatusBadgeLabel(input: {
  preference: ScreenTransportPreference;
  behavior: EffectiveScreenTransport;
  route: ScreenRouteKind;
}): string {
  const { preference, behavior, route } = input;
  if (behavior.liveState === "idle") {
    if (preference === "tcp") return "TCP";
    if (preference === "udp") return "UDP";
    return t("自动");
  }
  if (preference === "tcp") return "TCP";
  if (behavior.liveState === "udp_unavailable") return t("UDP 不可用");
  if (behavior.liveState === "udp_connecting") return t("UDP 连接中…");
  if (behavior.liveState === "udp_failed") return t("UDP 未连通");
  if (behavior.liveState === "udp_connected") {
    return preference === "auto" ? t("自动 · UDP") : compactUdpRouteBadge(route);
  }
  return preference === "auto" ? t("自动 · TCP") : "TCP";
}

export function transportPreferenceLabel(preference: ScreenTransportPreference): string {
  switch (preference) {
    case "auto": return t("自动（推荐）");
    case "udp": return t("仅 UDP");
    case "tcp": return t("仅 TCP");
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
      return t("已选择仅 UDP，但此主机需要更新后才能开启 UDP 传输，当前暂由 TCP 保持画面。");
    case "host_udp_disabled":
      return t("已选择仅 UDP，但此主机未开启 UDP 传输，当前暂由 TCP 保持画面。");
    case "paused_for_control":
      return t("已选择仅 UDP，但本轮控制当前使用 TCP，可随时重试 UDP。");
    case "relay_unavailable":
      return t("已选择仅 UDP，但 VPS 未提供本次会话的 UDP 中继，当前暂由 TCP 保持画面。");
    case "hd_decoder_unavailable":
      return t("已选择仅 UDP，但此查看端未确认当前尺寸的高清 UDP 解码，当前暂由 TCP 保持画面。");
    case "hd_not_negotiated":
      return t("已选择仅 UDP，但本次会话未协商高清 UDP，当前暂由 TCP 保持画面。");
    case "not_negotiated":
      return t("已选择仅 UDP，但本次会话未协商 UDP，当前暂由 TCP 保持画面。");
    case "signaling":
      return t("已选择仅 UDP，但 UDP 信令未完成，当前暂由 TCP 保持画面。");
    case "ice":
      return t("已选择仅 UDP，但 UDP 未建立可用的 ICE 链路，当前暂由 TCP 保持画面。");
    case "dtls":
      return t("已选择仅 UDP，但 UDP 的 DTLS 握手未完成，当前暂由 TCP 保持画面。");
    case "media":
    default:
      return t("已选择仅 UDP，但 UDP 未持续收到可验证的画面，当前暂由 TCP 保持画面。");
  }
}

/** Help under the selector. Only a session that negotiated control-safe
 * switching (`rtcHandover`) may promise that switching keeps control. */
export function transportSwitchHelpLabel(controlSafe: boolean): string {
  return controlSafe
    ? t("切换立即生效且不中断控制，按设备与主机记住选择。")
    : t("控制中切换可能会停止控制，需要重新开始控制；按设备与主机记住选择。");
}

export function canRetryUdpIssue(issue?: ScreenTransportUdpIssue): boolean {
  return issue === "paused_for_control"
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
      description: t("优先尝试 UDP，不可用时自动保持 TCP"),
      disabled: false,
    },
    {
      value: "udp",
      label: t("仅 UDP"),
      description: hostUdpAvailability.available
        ? t("优先保持 UDP 传输，未连通时提示状态并支持重试")
        : transportUdpUnavailableReasonLabel(hostUdpAvailability.reason),
      disabled: !hostUdpAvailability.available,
      ...(!hostUdpAvailability.available ? { unavailableTag: t("不可用") } : {}),
    },
    {
      value: "tcp",
      label: t("仅 TCP"),
      description: t("停用 UDP，始终使用稳定的 TCP 传输"),
      disabled: false,
    },
  ];
}
