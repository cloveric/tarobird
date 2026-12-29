import { Box, Infinity as InfinityMark, Plug, Pointer } from "lucide-react";
import { ASSISTANT_NAMES, type AssistantKind, type AssistantOrigin } from "../../src/client-protocol/outside-assistants.js";
import { BrandIcon } from "./BotName.js";
import { t } from "./i18n.js";
import "./assistant-brand.css";

/** Known products carry their own name; the rest the name they gave themselves. */
export function assistantName(assistant: Pick<AssistantOrigin, "kind" | "name">): string {
  return assistant.kind === "other" ? assistant.name : ASSISTANT_NAMES[assistant.kind];
}
/** One small mark per product, so its tasks are recognised at a glance. */
export function AssistantMark({ kind, size = "row" }: { kind: AssistantKind; size?: "row" | "small" }) {
  return <span className="assistant-mark" data-kind={kind} data-size={size} aria-hidden="true">
    {kind === "grok" ? <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.3" strokeLinecap="round"><path d="M17.6 7.6A7 7 0 1 0 19 12"/><path d="M8.5 15.5 20 4"/></svg>
      : kind === "chatgpt" || kind === "codex" ? <BrandIcon brand="openai"/>
        : kind === "claude" || kind === "claude-code" ? <BrandIcon brand="claude"/>
          : kind === "muse" ? <InfinityMark/> : kind === "poke" ? <Pointer/> : kind === "cursor" ? <Box/> : <Plug/>}
  </span>;
}
/** Beside the title of a conversation an assistant started. */
export function AssistantTitleMark({ assistant }: { assistant?: AssistantOrigin }) {
  if (!assistant) return null;
  const label = t("来自 {0}", assistantName(assistant));
  return <span className="assistant-title-mark" role="img" aria-label={label} title={label}><AssistantMark kind={assistant.kind} size="small"/></span>;
}
/** Above a message an assistant sent in the owner's name. */
export function AssistantMessageSource({ assistant }: { assistant: AssistantOrigin }) {
  return <div className="bot-message-source assistant-message-source"><AssistantMark kind={assistant.kind} size="small"/><span>{t("来自 {0}", assistantName(assistant))}</span></div>;
}
