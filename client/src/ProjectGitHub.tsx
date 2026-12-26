import { useLayoutEffect, useRef, useState } from "react";
import { writeClipboardText } from "./clipboard-write.js";
import { invoke, isElectron } from "./desktop-bridge.js";
import { GithubIcon } from "./GithubIcon.js";
import { t } from "./i18n.js";
import { useDesktopLocalHost } from "./useDesktopLocalHost.js";

const command = "gh auth login --hostname github.com --web --skip-ssh-key";
type Source = { host: string; publicKey: string; code: string };
type Result = "opened" | "busy" | "configured" | "unavailable";

function LoginActions({ host, publicKey, expanded, busy }: { host: string; publicKey: string; expanded: boolean; busy?: boolean }) {
  // A loopback route or a matching display name does not identify this desktop.
  const { localHost } = useDesktopLocalHost(publicKey);
  const [result, setResult] = useState<Result | "checking">(), [copyNotice, setCopyNotice] = useState("");
  // Folding keeps this instance. Leaving this Host retires only its own attempt,
  // even if another view has already requested a login for the same public key.
  const pending = useRef<string | undefined>(undefined);
  useLayoutEffect(() => () => {
    const requestId = pending.current;
    if (!requestId) return;
    pending.current = undefined;
    void invoke("desktop_project_login_cancel", { publicKey, requestId }).catch(() => {});
  }, [publicKey]);
  const login = async () => {
    if (!localHost || busy || pending.current || result === "opened") return;
    const requestId = crypto.randomUUID();
    pending.current = requestId;
    setResult("checking");
    const next = await invoke<Result>("desktop_project_login", { publicKey, requestId }).catch(() => "unavailable" as const);
    if (pending.current !== requestId) return;
    pending.current = undefined;
    setResult(next);
  };
  const copy = async () => {
    try { await writeClipboardText(command); setCopyNotice(t("已复制")); }
    catch { setCopyNotice(t("未能复制，请手动选择命令。")); }
  };
  if (!expanded) return null;
  const platform = isElectron() && window.tarobotDesktop?.platform;
  if (result === "configured") return <div className="project-gh-help">
    <span role="status">{t("{0} 已有 GitHub 账号。请检查账号状态和仓库权限，然后重试。", host)}</span>
  </div>;
  return <div className="project-gh-help">
    <span>{t("在 {0} 的终端登录 GitHub CLI，授权后点「重试」。", host)}</span>
    <code dir="ltr">{command}</code>
    {localHost && (platform === "darwin" || platform === "win32") &&
      <button type="button" disabled={busy || result === "checking" || result === "opened"} onClick={login}>{t("在本机登录")}</button>}
    <button type="button" onClick={copy}>{t("复制登录命令")}</button>
    {copyNotice && <span role="status">{copyNotice}</span>}
    {result && <span role="status">{result === "opened" ? t("请在终端完成授权，然后重试。")
      : result === "checking" ? t("正在检查 GitHub CLI…")
      : result === "busy" ? t("已有登录请求正在处理，请稍后重试。") : t("终端未能打开，请复制命令手动登录。")}</span>}
  </div>;
}

export function ProjectGitHub({ source, repository, retry, busy }: { source: Source; repository?: string; retry?: () => void; busy?: boolean }) {
  // Mount lazily on first expansion. A read-only retry starts a new attempt
  // if the user cancelled in the terminal and the Host is still signed out.
  const [expanded, setExpanded] = useState<boolean>();
  const { host, code } = source;
  const missing = code === "github_cli_missing", signedOut = code === "github_cli_signed_out";
  // Older Hosts use the same failure for access denied and network errors.
  const problem = missing ? t("{0} 上没有安装 GitHub CLI（gh）。", host)
    : signedOut ? t("{0} 上的 GitHub CLI 还没有登录。", host)
    : repository ? t("{0} 无法读取 {1} 的 PR 和 Issue。请检查当前账号的仓库权限和网络连接。", host, repository)
    : t("{0} 无法读取 GitHub 仓库。请检查当前账号的仓库权限和网络连接。", host);
  return <div className="project-gh">
    <span role="alert"><GithubIcon size={15} strokeWidth={1.6}/>{problem}</span>
    {missing && <a href="https://cli.github.com/" target="_blank" rel="noopener noreferrer">{t("安装 GitHub CLI")}</a>}
    {signedOut && <button type="button" aria-expanded={expanded ?? false} onClick={() => setExpanded(!expanded)}>{t("连接 GitHub")}</button>}
    {retry && <button type="button" disabled={busy} onClick={() => { setExpanded(undefined); retry(); }}>{t("重试")}</button>}
    {expanded !== undefined && signedOut && <LoginActions key={source.publicKey} host={host} publicKey={source.publicKey} expanded={expanded} busy={busy}/>}
  </div>;
}
