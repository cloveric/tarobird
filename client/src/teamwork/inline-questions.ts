import {
  type Block,
  type CardElement,
  type ClientFrame,
  type Json,
  type Message,
} from "../../../src/client-protocol/index.js";
import {
  pendingCardActionKind,
  type PendingCardActionKind,
} from "../../../src/client-protocol/message-clear.js";
import type {
  TeamworkNode,
  TeamworkPendingApproval,
  TeamworkRun,
} from "../../../src/client-protocol/teamwork.js";
import type { AdhdHost } from "../AdhdBoard.js";
import type { HubConnection } from "../connection.js";
import { t } from "../i18n.js";
import { nativeQuestionData, type QuestionData } from "../question-draft.js";

export interface TeamworkWaitingNode {
  key: string;
  node: TeamworkNode;
  pendingApproval: TeamworkPendingApproval;
  host?: AdhdHost;
  hostOnline: boolean;
  readOnly: boolean;
  conversationId?: string;
}

export interface TeamworkApprovalAction {
  actionId: string;
  label: string;
  style?: CardElement["style"];
  decision?: string;
  confirm?: CardElement["confirm"];
  disabled?: boolean;
}

export type TeamworkPendingMessageInspection =
  | { status: "missing" }
  | { status: "resolved"; message: Message }
  | {
      status: "pending";
      kind: PendingCardActionKind;
      message: Message;
      cardMessage: Message;
      questionData?: QuestionData;
      questionActionId?: string;
      approvalActions: TeamworkApprovalAction[];
    };

export type TeamworkPendingCardState =
  | { status: "loading" }
  | {
      status: "ready";
      kind: PendingCardActionKind;
      message: Message;
      cardMessage: Message;
      questionData?: QuestionData;
      questionActionId?: string;
      approvalActions: TeamworkApprovalAction[];
      fromCache: boolean;
    }
  | {
      status: "offline";
      reason: "offline" | "read_only";
      kind?: PendingCardActionKind;
      message?: Message;
      cardMessage?: Message;
    }
  | {
      status: "resolved";
      message?: Message;
    }
  | {
      status: "unavailable";
      reason: "no_conversation" | "not_found" | "load_failed";
    };

export type TeamworkSubmissionStatus = "idle" | "submitting" | "submitted";

export function findTeamworkHost(
  hosts: readonly AdhdHost[],
  node: Pick<TeamworkNode, "hostPublicKey" | "hostId">,
): AdhdHost | undefined {
  return (
    hosts.find(host => host.host.publicKey === node.hostPublicKey) ??
    hosts.find(host => host.host.id === node.hostId)
  );
}

export function isConnectionSubmittable(connection: HubConnection | undefined): boolean {
  return (
    !!connection &&
    connection.state.status === "online" &&
    !connection.isReadOnly &&
    !connection.isClosed
  );
}

export function isTeamworkHostOnline(host: AdhdHost | undefined): boolean {
  return (
    !!host?.connection &&
    !host.blocked &&
    host.connection.state.status === "online" &&
    !host.connection.isClosed
  );
}

export function isTeamworkHostSubmittable(host: AdhdHost | undefined): boolean {
  return isTeamworkHostOnline(host) && !host!.connection!.isReadOnly;
}

export function waitingNodeKey(
  node: Pick<TeamworkNode, "id" | "hostPublicKey" | "conversationId">,
  pendingApproval: Pick<TeamworkPendingApproval, "messageId">,
): string {
  return `${node.id}:${node.hostPublicKey}:${node.conversationId ?? ""}:${pendingApproval.messageId}`;
}

export function submissionGuardKey(
  hostPublicKey: string,
  conversationId: string,
  messageId: string,
  version: number,
): string {
  return `${hostPublicKey}:${conversationId}:${messageId}:v${version}`;
}

/** Extract all nodes waiting on owner input/confirmation in an active Teamwork run. */
export function extractWaitingTeamworkNodes(
  nodes: readonly TeamworkNode[],
  run: TeamworkRun | undefined,
  hosts: readonly AdhdHost[],
): TeamworkWaitingNode[] {
  if (!run || (run.status !== "running" && run.status !== "watching")) return [];
  const waiting: TeamworkWaitingNode[] = [];
  for (const node of nodes) {
    const state = run.nodeStates[node.id];
    const pendingApproval = state?.pendingApproval;
    if (!pendingApproval?.messageId) continue;
    if (state.status === "completed" || state.status === "failed") continue;
    const host = findTeamworkHost(hosts, node);
    const hostOnline = isTeamworkHostOnline(host);
    const readOnly = !!host?.connection?.isReadOnly;
    waiting.push({
      key: waitingNodeKey(node, pendingApproval),
      node,
      pendingApproval,
      host,
      hostOnline,
      readOnly,
      conversationId: node.conversationId,
    });
  }
  return waiting;
}

export function disableCardElement(element: CardElement): CardElement {
  return {
    ...element,
    disabled: true,
    ...(element.children ? { children: element.children.map(disableCardElement) } : {}),
  };
}

export function extractPendingCardBlocks(message: Message): Extract<Block, { type: "card" }>[] {
  if (
    message.authorType !== "bot" ||
    message.forwardedFrom ||
    message.status === "deleted" ||
    message.status === "error" ||
    message.historyContext
  ) {
    return [];
  }
  return message.blocks.filter(
    (block): block is Extract<Block, { type: "card" }> =>
      block.type === "card" && pendingCardActionKind([block]) !== undefined,
  );
}

export function buildInlineCardMessage(
  message: Message,
  options: { disabled?: boolean } = {},
): Message {
  const cards = extractPendingCardBlocks(message);
  const blocks = options.disabled
    ? cards.map(card => ({ ...card, elements: card.elements.map(disableCardElement) }))
    : cards;
  return { ...message, blocks };
}

function extractQuestionFormFromBlocks(
  blocks: readonly Extract<Block, { type: "card" }>[],
): { data: QuestionData; actionId: string } | undefined {
  const visit = (elements: readonly CardElement[]): { data: QuestionData; actionId: string } | undefined => {
    for (const element of elements) {
      if (element.disabled) continue;
      if (element.type === "form") {
        const data = nativeQuestionData(element);
        const submit = element.children?.find(
          child => child.type === "button" && child.name === "askq_submit" && !child.disabled && child.actionId,
        );
        if (data && submit?.actionId) return { data, actionId: submit.actionId };
      }
      if (element.children?.length) {
        const nested = visit(element.children);
        if (nested) return nested;
      }
    }
    return undefined;
  };
  for (const block of blocks) {
    const found = visit(block.elements);
    if (found) return found;
  }
  return undefined;
}

function extractApprovalActionsFromBlocks(
  blocks: readonly Extract<Block, { type: "card" }>[],
): TeamworkApprovalAction[] {
  const actions: TeamworkApprovalAction[] = [];
  const seen = new Set<string>();
  const visit = (elements: readonly CardElement[]) => {
    for (const element of elements) {
      if (element.disabled) continue;
      if (element.type === "button" && element.actionId && !element.url) {
        const value =
          element.value && typeof element.value === "object" && !Array.isArray(element.value)
            ? (element.value as Record<string, unknown>)
            : undefined;
        const isAskqSubmit =
          element.name === "askq_submit" ||
          (value?.cctb_lark === "ask_user_question" && value.action === "form_submit");
        if (!isAskqSubmit && !seen.has(element.actionId)) {
          seen.add(element.actionId);
          actions.push({
            actionId: element.actionId,
            label: element.text?.trim() || t("确认"),
            style: element.style,
            decision: typeof value?.decision === "string" ? value.decision : undefined,
            confirm: element.confirm,
            disabled: element.disabled,
          });
        }
      }
      if (element.children?.length) visit(element.children);
    }
  };
  for (const block of blocks) visit(block.elements);
  return actions;
}

/** Inspect a conversation message to classify whether its interactive card is still pending or resolved. */
export function inspectTeamworkPendingMessage(
  message: Message | undefined,
): TeamworkPendingMessageInspection {
  if (!message) return { status: "missing" };
  const cards = extractPendingCardBlocks(message);
  if (cards.length === 0) {
    return { status: "resolved", message };
  }
  const kind = pendingCardActionKind(cards)!;
  const questionForm = extractQuestionFormFromBlocks(cards);
  const approvalActions = extractApprovalActionsFromBlocks(cards);
  return {
    status: "pending",
    kind,
    message,
    cardMessage: { ...message, blocks: cards },
    ...(questionForm ? { questionData: questionForm.data, questionActionId: questionForm.actionId } : {}),
    approvalActions,
  };
}

/** Read a pending card message from local cache first, falling back to Hub HTTP history when absent. */
export async function loadTeamworkPendingMessage(
  connection: Pick<HubConnection, "cache" | "http" | "state">,
  conversationId: string,
  messageId: string,
  options: { signal?: AbortSignal; allowHttpFallback?: boolean; maxPages?: number } = {},
): Promise<{ message?: Message; fromCache: boolean }> {
  const cached = await connection.cache.messages(conversationId).catch(() => [] as Message[]);
  const foundCached = cached.find(item => item.id === messageId);
  if (foundCached) return { message: foundCached, fromCache: true };

  const allowHttpFallback = options.allowHttpFallback ?? true;
  if (!allowHttpFallback || connection.state.status !== "online" || typeof connection.http !== "function") {
    return { message: undefined, fromCache: false };
  }

  const maxPages = Math.max(1, options.maxPages ?? 3);
  const seenCursors = new Set<string>();
  let before: string | undefined;
  for (let pageIndex = 0; pageIndex < maxPages; pageIndex++) {
    if (options.signal?.aborted) return { message: undefined, fromCache: false };
    const query = before ? `?${new URLSearchParams({ before })}` : "";
    const page = await connection.http<{ messages?: Message[]; nextBefore?: string }>(
      `/api/conversations/${encodeURIComponent(conversationId)}/messages${query}`,
      options.signal ? { signal: options.signal } : undefined,
    );
    if (!Array.isArray(page?.messages)) break;
    const found = page.messages.find(item => item.id === messageId);
    if (found) return { message: found, fromCache: false };
    before = typeof page.nextBefore === "string" && page.nextBefore ? page.nextBefore : undefined;
    if (!before || seenCursors.has(before)) break;
    seenCursors.add(before);
  }
  return { message: undefined, fromCache: false };
}

/** Per-card submission guard preventing duplicate or offline submissions across Team work inline cards. */
export class TeamworkInlineSubmissionGuard {
  private readonly states = new Map<string, TeamworkSubmissionStatus>();
  private readonly listeners = new Set<() => void>();

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(): void {
    this.listeners.forEach(listener => listener());
  }

  status(key: string): TeamworkSubmissionStatus {
    return this.states.get(key) ?? "idle";
  }

  isLocked(key: string): boolean {
    const state = this.status(key);
    return state === "submitting" || state === "submitted";
  }

  clear(key: string): void {
    if (this.states.delete(key)) this.emit();
  }

  reset(): void {
    if (this.states.size > 0) {
      this.states.clear();
      this.emit();
    }
  }

  async submit(input: {
    key: string;
    connection: Pick<HubConnection, "send" | "state" | "isReadOnly" | "isClosed" | "cache">;
    frame: Extract<ClientFrame, { type: "interaction.submit" }>;
    onAlreadyResolved?: () => void;
  }): Promise<void> {
    const { key, connection, frame, onAlreadyResolved } = input;
    if (this.isLocked(key)) {
      throw new Error(t("答案已提交，请勿重复操作。"));
    }
    if (connection.isReadOnly) {
      throw new Error(t("当前主机为只读模式，无法提交回答。"));
    }
    if (connection.state.status !== "online" || connection.isClosed) {
      throw new Error(t("主机当前离线，恢复连接后再提交。"));
    }
    this.states.set(key, "submitting");
    this.emit();
    try {
      // Re-check local cache immediately before sending to avoid double-submitting a card already answered elsewhere.
      const cached = await connection.cache.messages(frame.conversationId).catch(() => [] as Message[]);
      const latest = cached.find(item => item.id === frame.messageId);
      if (latest && inspectTeamworkPendingMessage(latest).status === "resolved") {
        onAlreadyResolved?.();
        throw new Error(t("该提问已处理，无需重复提交。"));
      }
      await connection.send(frame);
      this.states.set(key, "submitted");
      this.emit();
    } catch (error) {
      this.states.delete(key);
      this.emit();
      throw error;
    }
  }
}

export function buildInlineInteractionFrame(input: {
  conversationId: string;
  messageId: string;
  actionId: string;
  values?: Record<string, Json>;
  clientActionId?: string;
}): Extract<ClientFrame, { type: "interaction.submit" }> {
  return {
    v: 1,
    type: "interaction.submit",
    conversationId: input.conversationId,
    messageId: input.messageId,
    actionId: input.actionId,
    values: input.values ?? {},
    clientActionId: input.clientActionId ?? `action_${crypto.randomUUID()}`,
  };
}

export function unresolvedWaitingNodes(
  waitingNodes: readonly TeamworkWaitingNode[],
  cardStates: Readonly<Record<string, TeamworkPendingCardState>>,
): TeamworkWaitingNode[] {
  return waitingNodes.filter(item => cardStates[item.key]?.status !== "resolved");
}

export function countUnresolvedWaitingNodes(
  waitingNodes: readonly TeamworkWaitingNode[],
  cardStates: Readonly<Record<string, TeamworkPendingCardState>>,
): number {
  return unresolvedWaitingNodes(waitingNodes, cardStates).length;
}

export function pickNextWaitingNodeId(
  waitingNodes: readonly TeamworkWaitingNode[],
  cardStates: Readonly<Record<string, TeamworkPendingCardState>>,
  currentNodeId: string | undefined,
): string | undefined {
  const active = unresolvedWaitingNodes(waitingNodes, cardStates);
  if (active.length === 0) return undefined;
  if (currentNodeId && active.some(item => item.node.id === currentNodeId)) {
    return currentNodeId;
  }
  if (currentNodeId) {
    const previousIndex = waitingNodes.findIndex(item => item.node.id === currentNodeId);
    if (previousIndex >= 0) {
      for (let i = previousIndex + 1; i < waitingNodes.length; i++) {
        const candidate = waitingNodes[i]!;
        if (cardStates[candidate.key]?.status !== "resolved") return candidate.node.id;
      }
    }
  }
  return active[0]!.node.id;
}

export function waitingNodeKind(
  item: TeamworkWaitingNode,
  cardState: TeamworkPendingCardState | undefined,
): PendingCardActionKind | undefined {
  if (!cardState) return undefined;
  if (cardState.status === "ready") return cardState.kind;
  if (cardState.status === "offline") return cardState.kind;
  return undefined;
}
