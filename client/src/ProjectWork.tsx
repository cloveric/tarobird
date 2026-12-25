import { ArrowUpRight, CircleDot, GitPullRequest, LoaderCircle, MessageSquarePlus } from "lucide-react";
import { useId, useRef, useState, type ReactNode } from "react";
import { AvatarProvider, ConversationAvatar } from "./Avatar.js";
import { DesktopMenu, DesktopMenuPortalContext } from "./DesktopMenu.js";
import { getLocale, t } from "./i18n.js";
import type { OpenWork, ProjectEntry, ProjectView, PullRow, WorkOwner, WorkRow } from "./project-model.js";
import type { WorkSnapshot } from "./project-work.js";

const SHOWN = 3;

function OwnerPicture({ owner: { host, picture } }: { owner: WorkOwner }) {
  return <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}><span className="project-picture"><ConversationAvatar conversation={picture} size={18}/></span></AvatarProvider>;
}
export function pullLabel(state: PullRow["state"]): string {
  return state === "ready" ? t("可合并") : state === "conflict" ? t("有冲突") : state === "blocked" ? t("暂不能合并") : state === "draft" ? t("草稿") : t("检查中");
}
export function workProblem({ code, host }: { code: string; host: string }, repository: string): string {
  return code === "github_cli_missing" ? t("在 {0} 上安装并登录 GitHub CLI（gh）后，这里会显示 PR 和 Issue。", host)
    : code === "github_cli_signed_out" ? t("{0} 上的 GitHub CLI 还没有登录。在那台电脑的终端运行 gh auth login，然后重试。", host)
      : t("暂时读不到 {0} 的 PR 和 Issue，请重试。", repository);
}

/** The pull requests of one conversation, shown on its row. */
export function RowPulls({ pulls }: { pulls: readonly PullRow[] }) {
  return <span className="project-row-pulls" title={pulls.map(pull => `#${pull.number} ${pull.title}`).join("\n") || undefined}>{pulls.length > 0 && <><GitPullRequest size={14} aria-hidden="true"/>#{pulls[0]!.number}{pulls.length > 1 && <small>+{pulls.length - 1}</small>}</>}</span>;
}

/** What is open on GitHub in the project's repositories, below its conversations. Handing over
 * puts the request in the message box of the chosen conversation; the person sends it. */
export function ProjectWork({ project, work, snapshot, loading, retry, picture, hostLabel, open, start }: {
  project: ProjectView; work: OpenWork; snapshot: WorkSnapshot; loading: boolean; retry: () => void;
  picture: (entry: ProjectEntry) => ReactNode; hostLabel: (entry: ProjectEntry) => string;
  open: (hostId: string, conversationId: string, draft?: string) => void; start: (draft: string) => void;
}) {
  const [all, setAll] = useState<{ pulls?: boolean; issues?: boolean }>({}), [menu, setMenu] = useState<string>();
  const trigger = useRef<HTMLButtonElement>(null), id = useId();
  const known = project.repositories.map(name => ({ name, ...snapshot[name.toLowerCase()] }));
  const failed = known.find(item => item.error), read = known.some(item => item.work);
  const several = project.repositories.length > 1;
  const people = project.entries.filter(entry => entry.kind !== "teamwork" && entry.online);
  const handOver = (row: WorkRow, draft: string, label: string) => {
    const key = `${row.key}:${label}`, expanded = menu === key;
    return <>
      <button ref={expanded ? trigger : undefined} type="button" className="project-work-action" aria-label={`${label} #${row.number}`} aria-expanded={expanded} aria-controls={expanded ? id : undefined} onClick={event => { trigger.current = event.currentTarget; setMenu(expanded ? undefined : key); }}>{label}</button>
      {expanded && <DesktopMenuPortalContext.Provider value><DesktopMenu id={id} className="project-assign" label={t("交给项目里的对话")} open close={() => setMenu(undefined)} trigger={trigger} placement="down-end" restoreFocusOnSelect={false}>
        {people.length > 0 && <><p className="desktop-menu-heading">{t("交给项目里的对话")}</p>
          {people.map(entry => <button key={entry.key} type="button" data-item={entry.key} onClick={() => open(entry.hostId, entry.item.id, draft)}>{picture(entry)}<span className="desktop-menu-label">{entry.title}</span><span className="desktop-menu-value">{hostLabel(entry)}</span></button>)}<hr/></>}
        <button type="button" onClick={() => start(draft)}><MessageSquarePlus size={16} aria-hidden="true"/><span className="desktop-menu-label">{t("新开对话…")}</span><span className="desktop-menu-value">{t("选主机和 Bot")}</span></button>
      </DesktopMenu></DesktopMenuPortalContext.Provider>}
    </>;
  };
  const line = (row: WorkRow, icon: ReactNode, state: ReactNode, action: ReactNode) => <li key={row.key} data-work={`${row.repository}#${row.number}`}>
    {icon}<span className="project-work-number" data-repository={several || undefined}>{several && <small>{row.repository.split("/")[1]}</small>}#{row.number}</span>
    <a className="project-work-title" href={row.url} target="_blank" rel="noopener noreferrer" title={row.title}>{row.title}</a>
    {row.owner ? <button type="button" className="project-work-owner" title={row.owner.title} onClick={() => open(row.owner!.host.id, row.owner!.id)}><OwnerPicture owner={row.owner}/><span>{row.owner.title}</span></button> : <span/>}
    {state}<span className="project-work-end">{action}</span></li>;
  const pull = (row: PullRow) => {
    const draft = `${t("这个 PR 和目标分支有冲突，请解决：{0}", row.title)}\n${row.url}`;
    return line(row, <GitPullRequest size={15} aria-hidden="true"/>,
      <span className="project-work-state" data-state={row.state} title={row.state === "blocked" ? t("还没满足仓库的合并要求，例如审阅或检查。") : undefined}><i aria-hidden="true"/>{pullLabel(row.state)}</span>,
      row.state !== "conflict" ? <a className="project-work-link" href={row.url} target="_blank" rel="noopener noreferrer" aria-label={t("在 GitHub 打开 #{0}", row.number)} title={t("在 GitHub 打开 #{0}", row.number)}><ArrowUpRight size={16} aria-hidden="true"/></a>
        : row.owner?.host.connection.state.status === "online" ? <button type="button" className="project-work-action" aria-label={`${t("让它处理")} #${row.number}`} onClick={() => open(row.owner!.host.id, row.owner!.id, draft)}>{t("让它处理")}</button>
          : handOver(row, draft, t("指派")));
  };
  const issue = (row: WorkRow) => line(row, <CircleDot size={15} aria-hidden="true"/>, null, handOver(row, `${t("请处理这个 Issue：{0}", row.title)}\n${row.url}`, t("指派")));
  const section = (kind: "pulls" | "issues", title: string, more: boolean, rows: ReactNode[], empty: string) => <section className="project-work" data-kind={kind} aria-label={title}>
    <header><h2>{title}</h2><span>{rows.length}{more && "+"}</span>
      {rows.length > SHOWN && <button type="button" aria-expanded={!!all[kind]} onClick={() => setAll(old => ({ ...old, [kind]: !old[kind] }))}>{all[kind] ? t("收起") : t("查看全部")}</button>}</header>
    {rows.length > 0 ? <ul>{all[kind] ? rows : rows.slice(0, SHOWN)}</ul> : <p>{empty}</p>}
  </section>;
  return <>
    {failed && <p className="project-work-note" role="alert">{workProblem(failed.error!, failed.name)} <button type="button" disabled={loading} onClick={retry}>{t("重试")}</button></p>}
    {!failed && !read && <p className="project-work-note" role="status"><LoaderCircle className="spin" size={14} aria-hidden="true"/>{t("正在读取 PR 和 Issue…")}</p>}
    {read && section("pulls", getLocale() === "en" ? "Pull requests" : "PR", work.morePulls, work.pulls.map(pull), t("没有打开的 PR"))}
    {read && section("issues", getLocale() === "en" ? "Issues" : "Issue", work.moreIssues, work.issues.map(issue), t("没有打开的 Issue"))}
  </>;
}
