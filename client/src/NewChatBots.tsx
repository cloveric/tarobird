import { useLayoutEffect, useRef, useState } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import type { Conversation, Message } from "../../src/client-protocol/index.js";
import { firstPromptTitle } from "../../src/client-protocol/first-prompt-title.js";
import { Avatar, AvatarProvider } from "./Avatar.js";
import { botLabels } from "./bot-references.js";
import type { Bot, HubConnection } from "./connection.js";
import { recentConversationOrder } from "./conversation-inbox.js";
import type { ForwardHostTarget } from "./cross-host-forward.js";
import { HubHttpError } from "./http-error.js";
import { t } from "./i18n.js";
import { messagePreview } from "./message-preview.js";
import { conversationCreationError } from "./NewConversation.js";
import "./new-chat-bots.css";

type NewChatHost = Pick<ForwardHostTarget, "id" | "name" | "connection" | "conversations" | "activity" | "currentHost">;
export type NewChatChoice<H extends NewChatHost = NewChatHost> = { host: H; bot: Bot; name: string };

/** Bots that can start a conversation now, the most recently used first.
 * Creating one needs its Host online; a dispatcher's worker never chats directly. */
export function newChatChoices<H extends NewChatHost>(hosts: readonly H[]): NewChatChoice<H>[] {
  return hosts.flatMap(host => {
    const { connection } = host;
    if (connection.state.status !== "online" || connection.isClosed || connection.isReadOnly || connection.identity.pendingPairing) return [];
    const used = new Map<string, number>();
    for (const chat of host.conversations) {
      const { sortAt } = recentConversationOrder(host.id, chat, host.activity?.[chat.id]);
      for (const id of chat.botIds) used.set(id, Math.max(used.get(id) ?? 0, sortAt));
    }
    const labels = botLabels(connection.state.bots);
    return connection.state.bots.filter(bot => !bot.deletedAt && bot.role !== "worker")
      .map(bot => ({ host, bot, name: labels.get(bot.id) ?? bot.name, usedAt: used.get(bot.id) ?? 0 }));
  }).sort((a, b) => b.usedAt - a.usedAt);
}

export function matchNewChats<H extends NewChatHost>(choices: NewChatChoice<H>[], query: string): NewChatChoice<H>[] {
  const key = query.trim().toLowerCase();
  return key ? choices.filter(({ host, name }) => `${name} ${host.name}`.toLowerCase().includes(key)) : choices;
}

/** Stands in for the chosen destination until sending creates the conversation. */
export function plannedChat({ bot, name }: Pick<NewChatChoice, "bot" | "name">): Conversation {
  return { id: "", type: "direct", title: t("新对话 · {0}", name), ownerId: "", botIds: [bot.id], archived: false, createdAt: 0 };
}

/** The Hub names a chat after its first typed prompt, which excludes a forward.
 * Same rule here; empty (files only) leaves the title to the first prompt. */
export function forwardedChatTitle(message: Message): string {
  if (typeof Intl.Segmenter !== "function") return "";
  const lines = messagePreview(message).text.split(/\r?\n/).map(line => line
    .replace(/^\s*(?:(?:#{1,6}|>|[-*+]|\d+[.)])\s+)+/, "")
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\*\*|__|~~|`+/g, "")
    .replace(/\\([\\`*_{}[\]<>#+.!|~-])/g, "$1").trim());
  return lines.map(firstPromptTitle).find(Boolean) ?? "";
}

/** Repeating the same action ID returns the same conversation, so a retry
 * after a lost reply never leaves a second one. */
export async function createNewChat(connection: HubConnection, bot: Bot, clientActionId: string, title = ""): Promise<Conversation> {
  try {
    return await connection.createConversation({ v: 1, type: "conversation.create", conversationType: "direct", botIds: [bot.id], clientActionId,
      ...(title ? { title } : { title: t("与 {0} 的新对话", bot.name).slice(0, 256), titleFromFirstPrompt: true }) });
  } catch (error) {
    throw new Error(error instanceof HubHttpError && error.status >= 400 && error.status < 500
      ? conversationCreationError(error) : t("暂未收到创建结果，请重试。重试会继续同一次创建。"));
  }
}

export function NewChatBots<H extends NewChatHost>({ choices, selected, showHost, disabled, choose }: {
  choices: NewChatChoice<H>[]; selected?: { hostId: string; botId: string }; showHost: boolean; disabled?: boolean; choose: (choice: NewChatChoice<H>) => void;
}) {
  const row = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState({ before: false, after: false });
  const measure = () => {
    const node = row.current; if (!node) return;
    const before = node.scrollLeft > 1, after = node.scrollLeft + node.clientWidth < node.scrollWidth - 1;
    setMore(old => old.before === before && old.after === after ? old : { before, after });
  };
  useLayoutEffect(() => {
    const node = row.current; if (!node) return;
    // Reopening the picker shows the Bot chosen before, even far along the row.
    const active = node.querySelector<HTMLElement>("[aria-pressed=true]");
    if (active) node.scrollLeft = active.offsetLeft - (node.clientWidth - active.offsetWidth) / 2;
    const observer = new ResizeObserver(measure); observer.observe(node);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(measure, [choices.length]);
  const page = (direction: 1 | -1) => row.current?.scrollBy({ left: direction * row.current.clientWidth * .8, behavior: "smooth" });
  if (!choices.length) return null;
  return <div className="new-chat-bots">
    <p>{t("新对话 · 选一个 Bot")}</p>
    <div ref={row} className="new-chat-row" role="group" aria-label={t("新对话 · 选一个 Bot")} onScroll={measure}>
      {choices.map(choice => {
        const { host, bot, name } = choice;
        const label = `${t("新对话 · {0}", name)}${showHost ? ` · ${host.name}` : ""}`;
        const button = <button type="button" key={`${host.id}\0${bot.id}`} className="new-chat-bot" value={bot.id} data-host={host.id} aria-label={label} title={showHost ? `${name} · ${host.name}` : name}
          aria-pressed={selected?.hostId === host.id && selected.botId === bot.id} disabled={disabled} onClick={() => choose(choice)}>
          <Avatar kind="bot" id={bot.id} name={name} size={46}/><span>{name}</span>{showHost && <small>{host.name}</small>}
        </button>;
        // Avatars belong to the Host that owns the Bot, even for equal Bot IDs.
        return host.currentHost ? button : <AvatarProvider key={`${host.id}\0${bot.id}`} connection={host.connection} conversations={host.conversations}>{button}</AvatarProvider>;
      })}
    </div>
    {more.before && <button type="button" className="new-chat-more is-before" tabIndex={-1} aria-hidden="true" onClick={() => page(-1)}><ChevronLeft size={17}/></button>}
    {more.after && <button type="button" className="new-chat-more is-after" tabIndex={-1} aria-hidden="true" onClick={() => page(1)}><ChevronRight size={17}/></button>}
  </div>;
}
