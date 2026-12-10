import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { ChevronUp, CircleAlert, CircleCheck, LoaderCircle, RotateCcw, SendHorizontal, WandSparkles } from "lucide-react";
import { t, useLocale } from "../i18n.js";
import { TeamworkAssistantPicker, type RenderAssistantAvatar, type TeamworkAssistantOption } from "./TeamworkAssistantPicker.js";
import "./teamwork-assistant.css";

export type { RenderAssistantAvatar, TeamworkAssistantOption };

export interface TeamworkAssistantMessage {
  id: string;
  role: "user" | "assistant" | "error";
  text: string;
  at: number;
  applied?: boolean;
  editorKey?: string;
  editorName?: string;
}

export interface TeamworkAssistantPanelProps {
  options: readonly TeamworkAssistantOption[];
  selectedKey: string;
  onSelect: (key: string) => void;
  /** Draws the original avatar of a Bot or conversation, bound to its own host. */
  renderAvatar: RenderAssistantAvatar;
  /** Resolves true when the request was accepted; the draft is cleared only then. */
  onSubmit: (request: string) => Promise<boolean>;
  /** Conversation timeline of requests, Bot replies, applied edits, and errors. */
  messages?: readonly TeamworkAssistantMessage[];
  /** Clears the current edit chat history and starts a fresh thread. */
  onResetThread?: () => void;
  /** The workflow cannot be edited right now (running, saving…). */
  disabled: boolean;
  /** The chosen Bot is working on a request. */
  busy: boolean;
  /** Progress while busy, the result once it is done. */
  status: string;
  error: string;
  /** Start as the one-line launcher, e.g. when the canvas already has nodes. */
  defaultCollapsed?: boolean;
}

const TEXTAREA_MAX_HEIGHT = 220;
const PANEL_DEFAULT_WIDTH = 420;
const PANEL_MIN_WIDTH = 340;
const PANEL_MAX_WIDTH = 560;

function formatMessageTime(at: number, locale: string): string {
  try {
    return new Date(at).toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });
  } catch {
    return "";
  }
}

/**
 * Lets a Bot build or adjust the workflow on the canvas through a resizable
 * chat-style panel. It only edits the workflow: it never starts a run and never
 * writes the overall goal, which stays in the run bar at the bottom of the canvas.
 */
export function TeamworkAssistantPanel({
  options,
  selectedKey,
  onSelect,
  renderAvatar,
  onSubmit,
  messages = [],
  onResetThread,
  disabled,
  busy,
  status,
  error,
  defaultCollapsed = false,
}: TeamworkAssistantPanelProps) {
  const locale = useLocale();
  const [collapsed, setCollapsed] = useState(defaultCollapsed);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [picking, setPicking] = useState(false);
  const [panelWidth, setPanelWidth] = useState(PANEL_DEFAULT_WIDTH);
  const [resizing, setResizing] = useState(false);
  const sendingRef = useRef(false);
  const mountedRef = useRef(true);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const launcherRef = useRef<HTMLButtonElement>(null);
  const rootRef = useRef<HTMLElement>(null);
  const timelineRef = useRef<HTMLDivElement>(null);
  const focusAfterToggle = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const selected = options.find(option => option.key === selectedKey);
  const request = draft.trim();
  const working = sending || busy;
  const canSend = !disabled && !working && Boolean(selected) && request.length > 0;

  // Scrolling or pinching over the panel scrolls the panel, never the canvas: the
  // stage zooms on Ctrl/⌘ + wheel through a native listener, so stop it natively.
  useEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const onWheel = (event: WheelEvent) => {
      event.stopPropagation();
      if (event.ctrlKey || event.metaKey) event.preventDefault();
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, []);

  useLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, TEXTAREA_MAX_HEIGHT)}px`;
  }, [draft, collapsed, panelWidth]);

  useEffect(() => {
    if (collapsed) return;
    const el = timelineRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
  }, [messages.length, working, collapsed]);

  useEffect(() => {
    if (!focusAfterToggle.current) return;
    focusAfterToggle.current = false;
    if (collapsed) launcherRef.current?.focus();
    else textareaRef.current?.focus();
  }, [collapsed]);

  const toggle = (next: boolean) => {
    focusAfterToggle.current = true;
    setCollapsed(next);
  };

  const submit = async () => {
    if (!canSend || sendingRef.current) return;
    sendingRef.current = true;
    setSending(true);
    let accepted = false;
    try {
      accepted = await onSubmit(request);
    } catch {
      accepted = false;
    } finally {
      sendingRef.current = false;
    }
    if (!mountedRef.current) return;
    setSending(false);
    if (accepted) setDraft("");
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    void submit();
  };

  const handleTextareaKeyDown = (event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
    if (!event.metaKey && !event.ctrlKey) return;
    event.preventDefault();
    void submit();
  };

  const startResize = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || !event.isPrimary) return;
    event.preventDefault();
    event.stopPropagation();
    const handle = event.currentTarget;
    const startX = event.clientX;
    const startWidth = rootRef.current?.getBoundingClientRect().width ?? panelWidth;
    const stageWidth = rootRef.current?.parentElement?.getBoundingClientRect().width ?? 0;
    const maxWidth = stageWidth > 0 ? Math.max(PANEL_MIN_WIDTH, Math.min(PANEL_MAX_WIDTH, stageWidth - 32)) : PANEL_MAX_WIDTH;
    setResizing(true);
    handle.setPointerCapture?.(event.pointerId);
    const onMove = (moveEvent: PointerEvent) => {
      if (moveEvent.pointerId !== event.pointerId) return;
      const next = Math.round(Math.max(PANEL_MIN_WIDTH, Math.min(maxWidth, startWidth + (moveEvent.clientX - startX))));
      setPanelWidth(next);
    };
    const stop = (endEvent?: PointerEvent) => {
      if (endEvent && endEvent.pointerId !== event.pointerId) return;
      setResizing(false);
      handle.releasePointerCapture?.(event.pointerId);
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
  };

  const handleResizeKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    const delta = event.key === "ArrowRight" ? 24 : -24;
    setPanelWidth(prev => Math.max(PANEL_MIN_WIDTH, Math.min(PANEL_MAX_WIDTH, prev + delta)));
  };

  // The panel floats over the canvas: a press inside it must not pan the canvas
  // or clear the selected node.
  const keepPointerInside = (event: ReactPointerEvent<HTMLElement>) => event.stopPropagation();

  let tone: "idle" | "busy" | "error" | "done" = "idle";
  let message = t("Ctrl/⌘ + Enter 发送");
  if (busy) {
    tone = "busy";
    message = status || t("Bot 正在修改工作流…");
  } else if (error) {
    tone = "error";
    message = error;
  } else if (sending) {
    tone = "busy";
    message = t("正在发送…");
  } else if (status) {
    tone = "done";
    message = status;
  }

  const title = t("编辑助手");
  const lede = t("像普通对话一样沟通，帮你搭建或调整工作流");
  const hasHistory = messages.length > 0;
  const errorShownInTimeline = hasHistory && Boolean(error) && messages.at(-1)?.role === "error" && messages.at(-1)?.text === error;
  const footerTone = errorShownInTimeline ? "idle" : tone;
  const footerMessage = errorShownInTimeline ? t("Ctrl/⌘ + Enter 发送") : message;
  const panelStyle = !collapsed ? ({ "--assistant-width": `${panelWidth}px` } as CSSProperties) : undefined;

  return (
    <section
      ref={rootRef}
      style={panelStyle}
      className={`teamwork-assistant ${collapsed ? "is-collapsed" : "is-open"} ${picking && !collapsed ? "is-picking" : ""} ${resizing ? "is-resizing" : ""} ${hasHistory ? "has-history" : ""}`}
      aria-label={t("工作流编辑助手")}
      data-tone={tone}
      onPointerDown={keepPointerInside}
    >
      {collapsed ? (
        <button
          ref={launcherRef}
          type="button"
          className="teamwork-assistant-launcher"
          aria-expanded={false}
          title={t("展开编辑助手")}
          onClick={() => toggle(false)}
        >
          <span className="teamwork-assistant-mark" aria-hidden="true">
            <WandSparkles size={14} />
          </span>
          <span className="teamwork-assistant-launcher-copy">
            <strong>{title}</strong>
            <span>{lede}</span>
          </span>
          {working && (
            <span className="teamwork-assistant-launcher-state is-busy">
              <LoaderCircle size={13} className="spin" aria-hidden="true" />
              <span className="teamwork-assistant-sr">{t("处理中")}</span>
            </span>
          )}
          {!working && tone === "error" && (
            <span className="teamwork-assistant-launcher-state is-error">
              <CircleAlert size={13} aria-hidden="true" />
              <span className="teamwork-assistant-sr">{error}</span>
            </span>
          )}
        </button>
      ) : (
        <form className="teamwork-assistant-card" onSubmit={handleSubmit} aria-busy={working}>
          {working && <div className="teamwork-assistant-progress" aria-hidden="true" />}
          <header className="teamwork-assistant-header">
            <span className="teamwork-assistant-mark" aria-hidden="true">
              <WandSparkles size={15} />
            </span>
            <div className="teamwork-assistant-heading">
              <h3>{title}</h3>
              <p>{lede}</p>
            </div>
            <div className="teamwork-assistant-header-actions">
              {hasHistory && onResetThread && (
                <button
                  type="button"
                  className="teamwork-assistant-text-btn"
                  disabled={working}
                  onClick={onResetThread}
                  title={t("清空重开")}
                >
                  <RotateCcw size={12} aria-hidden="true" />
                  <span>{t("清空重开")}</span>
                </button>
              )}
              <button
                type="button"
                className="teamwork-assistant-icon-btn"
                aria-expanded={true}
                aria-label={t("收起编辑助手")}
                title={t("收起编辑助手")}
                onClick={() => toggle(true)}
              >
                <ChevronUp size={14} />
              </button>
            </div>
          </header>

          <div className="teamwork-assistant-field teamwork-assistant-recipient">
            <span className="teamwork-assistant-label-row">
              <span className="teamwork-assistant-label" aria-hidden="true">{t("交给")}</span>
              {hasHistory && <span className="teamwork-assistant-context-note">{t("连续对话保留上下文")}</span>}
            </span>
            <TeamworkAssistantPicker
              options={options}
              selectedKey={selectedKey}
              onSelect={onSelect}
              renderAvatar={renderAvatar}
              disabled={working}
              onOpenChange={setPicking}
            />
          </div>

          {(hasHistory || working) && (
            <div
              ref={timelineRef}
              className="teamwork-assistant-messages"
              role="log"
              aria-live="polite"
              aria-label={t("编辑助手")}
            >
              {messages.map(item => {
                const time = formatMessageTime(item.at, locale);
                if (item.role === "user") {
                  return (
                    <article key={item.id} className="teamwork-assistant-msg is-user">
                      <div className="teamwork-assistant-msg-meta">
                        <span>{t("我")}</span>
                        {time && <time>{time}</time>}
                      </div>
                      <div className="teamwork-assistant-msg-bubble">{item.text}</div>
                    </article>
                  );
                }
                if (item.role === "error") {
                  return (
                    <article key={item.id} className="teamwork-assistant-msg is-error" role="alert">
                      <div className="teamwork-assistant-error-card">
                        <CircleAlert size={14} aria-hidden="true" />
                        <span>{item.text}</span>
                      </div>
                    </article>
                  );
                }
                const editorOption = options.find(opt => opt.key === item.editorKey) ?? selected;
                return (
                  <article key={item.id} className={`teamwork-assistant-msg is-bot ${item.applied ? "is-applied" : ""}`}>
                    <div className="teamwork-assistant-msg-meta">
                      {editorOption && (
                        <span className="teamwork-assistant-msg-avatar" aria-hidden="true">
                          {renderAvatar(editorOption, 18)}
                        </span>
                      )}
                      <strong>{item.editorName || selected?.botName || title}</strong>
                      {time && <time>{time}</time>}
                    </div>
                    {item.applied ? (
                      <div className="teamwork-assistant-applied-badge">
                        <CircleCheck size={14} aria-hidden="true" />
                        <span>{item.text}</span>
                      </div>
                    ) : (
                      <div className="teamwork-assistant-msg-bubble">{item.text}</div>
                    )}
                  </article>
                );
              })}
              {working && (
                <div className="teamwork-assistant-msg is-bot is-working">
                  <div className="teamwork-assistant-msg-bubble">
                    <LoaderCircle size={13} className="spin" aria-hidden="true" />
                    <span>{status || t("Bot 正在修改工作流…")}</span>
                  </div>
                </div>
              )}
            </div>
          )}

          <div className="teamwork-assistant-composer">
            <label className="teamwork-assistant-field">
              <span className="teamwork-assistant-label-row">
                <span className="teamwork-assistant-label">{t("修改要求")}</span>
              </span>
              <textarea
                ref={textareaRef}
                className="teamwork-assistant-input"
                rows={hasHistory ? 3 : 4}
                value={draft}
                readOnly={sending}
                placeholder={
                  hasHistory
                    ? t("继续补充修改要求，或直接回复 Bot 的追问（支持粘贴多段文本与链接）…")
                    : t("例如：搭一个先调研、再撰写、最后审校的流程；或在审校之后加一个发布节点")
                }
                onChange={event => setDraft(event.target.value)}
                onKeyDown={handleTextareaKeyDown}
              />
            </label>

            <p className="teamwork-assistant-scope">
              {t("只修改画布里的节点和连线；不会开始执行，也不改动底部的总任务目标。")}
            </p>

            <footer className="teamwork-assistant-footer">
              <div className={`teamwork-assistant-status is-${footerTone}`} role="status" aria-live="polite">
                {footerTone === "busy" && <LoaderCircle size={12} className="spin" aria-hidden="true" />}
                {footerTone === "done" && <CircleCheck size={12} aria-hidden="true" />}
                {footerTone === "error" && <CircleAlert size={12} aria-hidden="true" />}
                <span>{footerMessage}</span>
              </div>
              <button type="submit" className="teamwork-assistant-send" disabled={!canSend}>
                {sending ? <LoaderCircle size={13} className="spin" /> : <SendHorizontal size={13} />}
                {t("交给 Bot 修改")}
              </button>
            </footer>
          </div>

          <div
            className="teamwork-assistant-resize"
            role="separator"
            aria-orientation="vertical"
            aria-label={t("调整编辑助手面板宽度")}
            aria-valuemin={PANEL_MIN_WIDTH}
            aria-valuemax={PANEL_MAX_WIDTH}
            aria-valuenow={panelWidth}
            tabIndex={0}
            onPointerDown={startResize}
            onKeyDown={handleResizeKeyDown}
          />
        </form>
      )}
    </section>
  );
}
