import { ArrowLeft, ArrowUpRight, ChevronRight, CircleDot, GitPullRequest, Plus, Search, X } from "lucide-react";
import { useState, useSyncExternalStore } from "react";
import { GithubIcon } from "./GithubIcon.js";
import { t, useLocale } from "./i18n.js";
import type { MobileInboxState } from "./mobile-inbox-store.js";
import { RepositoryDialog } from "./ProjectDialogs.js";
import { EntryPicture, hostLabel, kindLabel, ProjectUpdates, StateMark, stateLabel } from "./ProjectViews.js";
import { pullLabel, workProblem } from "./ProjectWork.js";
import { buildProjects, filterProjects, openWork, projectCandidates, projectSections, type ProjectHost, type ProjectView, type ProjectWorkflow, type PullRow, type WorkRow } from "./project-model.js";
import { readProjects, subscribeProjects } from "./project-store.js";
import { useProjectWork } from "./project-work.js";
import type { MobileTeamworkListProps } from "./teamwork/MobileTeamworkList.js";
import "./conversation-creation.css";
import "./mobile-projects.css";

type Selection = NonNullable<MobileInboxState["projects"]>;
type Props = {
  hosts: ProjectHost[];
  filter: string;
  state: Selection;
  change: (next: Selection) => void;
  select: (hostId: string, conversationId: string) => void;
  workflows: readonly ProjectWorkflow[];
  openWorkflow?: MobileTeamworkListProps["open"];
};

/** Phone projects use the same assignments as desktop. Only the visible page
 * reads workspaces and only the selected project asks GitHub for work. */
export default function MobileProjects(props: Props) {
  useLocale();
  const { hosts, filter, state, change } = props;
  const [picking, setPicking] = useState(false);
  const snapshot = useSyncExternalStore(subscribeProjects, readProjects, readProjects);
  const scope = filter ? hosts.filter(host => host.id === filter) : hosts;
  const projects = buildProjects(snapshot, projectCandidates(scope, props.workflows), scope);
  const project = projects.find(item => item.id === state.id);
  const matches = state.id ? [] : filterProjects(projects, undefined, state.query);
  const groups = projectSections(matches);
  const list = (title: string, rows: ProjectView[]) => rows.length > 0 && <section>
    <h2>{title}</h2>
    {rows.map(row => <button type="button" className="mp-row mp-project" key={row.id} onClick={() => change({ ...state, id: row.id })}>
      <span className="mp-repo"><GithubIcon size={20}/></span>
      <span className="mp-copy"><strong>{row.name}</strong><small>{row.repositories.join(" · ")}</small></span>
      {row.asking ? <span className="project-asking" aria-label={t("{0} 项待处理", row.asking)}>{row.asking}</span> : <span className="mp-count" aria-label={t("{0} 个对话", row.entries.length)}>{row.entries.length}</span>}
      <ChevronRight size={16} aria-hidden="true"/>
    </button>)}
  </section>;
  return <div className="mobile-projects">
    <ProjectUpdates connections={hosts.map(host => host.connection)} workspaceHosts={scope}/>
    {state.id ? <>
      <button type="button" className="mp-back" onClick={() => change({ query: state.query })}><ArrowLeft size={17}/>{t("返回项目列表")}</button>
      {project ? <Details {...props} hosts={scope} project={project}/> : <p role="status">{t("没有符合的项目或对话")}</p>}
    </> : <>
      <div className="mp-tools">
        <div className="mp-search"><Search size={16}/><input type="text" aria-label={t("查找项目或对话")} placeholder={t("查找项目或对话…")} value={state.query} maxLength={256} onChange={event => change({ query: event.target.value })}/>
          {state.query && <button type="button" aria-label={t("清除查找")} onClick={() => change({ query: "" })}><X size={17}/></button>}
        </div>
        <button type="button" aria-label={t("添加项目")} onClick={() => setPicking(true)}><Plus size={21}/></button>
      </div>
      {list(t("置顶"), groups.pinned)}
      {list(t("最近"), groups.recent)}
      {list(t("不活跃 {0}", groups.inactive.length), groups.inactive)}
      {!matches.length && (projects.length ? <p>{t("没有符合的项目或对话")}</p> : <div className="mp-empty">
        <GithubIcon size={32}/><strong>{t("按 GitHub 项目整理对话")}</strong>
        <button type="button" className="primary" onClick={() => setPicking(true)}>{t("选择仓库")}</button>
      </div>)}
      {picking && <RepositoryDialog phone key={scope.filter(host => host.connection.projectsAvailable).map(host => host.publicKey).join(",")} hosts={scope} close={() => setPicking(false)} added={ids => { setPicking(false); change({ query: "", id: ids[0] }); }}/>}
    </>}
  </div>;
}

function Details({ project, hosts, state, change, select, openWorkflow }: Props & { project: ProjectView }) {
  const github = useProjectWork(project.repositories, hosts, "selection");
  const { snapshot } = github;
  const work = openWork(project.repositories, snapshot, hosts);
  const known = project.repositories.map(name => ({ name, ...snapshot[name.toLowerCase()] }));
  const failed = known.find(item => item.error);
  const section = state.section ?? "chats";
  const tabs = [
    ["chats", t("对话"), project.entries.length, false],
    ["issues", "Issue", work.issues.length, work.moreIssues],
    ["pulls", "PR", work.pulls.length, work.morePulls],
  ] as const;
  const read = known.every(item => item.work);
  const tasks: (WorkRow & { state?: PullRow["state"] })[] = section === "pulls" ? work.pulls : work.issues;
  return <>
    <div className="mp-heading"><GithubIcon size={23}/><div><strong>{project.name}</strong><small>{project.repositories.join(" · ")}</small></div></div>
    <div className="mp-switch" role="group" aria-label={t("项目")}>
      {tabs.map(([id, label, count, more]) => <button type="button" key={id} aria-pressed={section === id} onClick={() => change({ ...state, section: id })}>
        {label}{(id === "chats" || read) && <span>{count}{more && "+"}</span>}
      </button>)}
    </div>
    {section === "chats" ? <>
      {!project.entries.length && <p>{t("还没有对话")}</p>}
      {project.entries.map(entry => <button key={entry.key} type="button" className="mp-row"
        disabled={entry.teamwork ? !entry.online || !openWorkflow : false}
        onClick={() => entry.teamwork ? openWorkflow?.(entry.teamwork.source, entry.item.id) : select(entry.hostId, entry.row!.unreadTarget)}>
        <EntryPicture entry={entry} hosts={hosts} size={34}/>
        <span className="mp-copy"><strong>{entry.title}</strong><small>{[kindLabel(entry) ?? entry.row?.botNames.join("、"), hostLabel(entry)].filter(Boolean).join(" · ")}</small></span>
        {entry.state !== "idle" && <span aria-label={stateLabel(entry.state)}><StateMark state={entry.state}/></span>}
        {!!entry.row?.unread && <span className="mp-count">{entry.row.unread}</span>}
        <ChevronRight size={16} aria-hidden="true"/>
      </button>)}
    </> : <>
      {failed?.error && <p role="alert">{workProblem(failed.error, failed.name)} <button type="button" disabled={github.loading} onClick={github.retry}>{t("重试")}</button></p>}
      {!read && !failed && <p role="status">{github.offered ? t("正在读取 PR 和 Issue…") : t("请连接支持 GitHub 项目的主机")}</p>}
      {read && !tasks.length && !failed && <p>{section === "pulls" ? t("没有打开的 PR") : t("没有打开的 Issue")}</p>}
      {tasks.map(row => <a className="mp-row mp-task" key={row.key} href={row.url} target="_blank" rel="noopener noreferrer">
        {section === "pulls" ? <GitPullRequest size={18}/> : <CircleDot size={18}/>}
        <span className="mp-copy"><strong>{row.title}</strong><small>{known.length > 1 && row.repository + " · "}#{row.number}{row.state && " · " + pullLabel(row.state)}</small></span>
        <ArrowUpRight size={16}/>
      </a>)}
    </>}
  </>;
}
