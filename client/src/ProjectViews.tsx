import { ChevronRight, Ellipsis, Link2, MessageSquarePlus, Pencil, Pin, PinOff, Plus, Search, Trash2, Users, X } from "lucide-react";
import { useEffect, useId, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { PROJECT_ITEMS_LIMIT, type ProjectItem } from "../../src/client-protocol/projects.js";
import type { AgentState } from "./agent-state.js";
import { AvatarProvider, ConversationAvatar } from "./Avatar.js";
import { BusyMark } from "./BusyMark.js";
import { formatRowTime } from "./conversation-inbox.js";
import type { InboxFilter } from "./conversation-unread.js";
import { CreationDialog } from "./CreationDialog.js";
import { DesktopMenu } from "./DesktopMenu.js";
import { GithubIcon } from "./GithubIcon.js";
import { getLocale, t, useLocale } from "./i18n.js";
import { useLocalDay } from "./local-day.js";
import { AddToProjectDialog, RepositoryDialog } from "./ProjectDialogs.js";
import { useProjectConversationMenu } from "./ProjectConversationMenu.js";
import { ProjectFiles } from "./ProjectFiles.js";
import { ProjectWork, RowPulls } from "./ProjectWork.js";
import { useProjectWork } from "./project-work.js";
import { addToProject, buildProjects, filterProjects, openWork, projectCandidates, projectFilterTotals, projectSections, takeFromProject, type ProjectEntry, type ProjectHost, type ProjectView, type ProjectWorkflow, type PullRow } from "./project-model.js";
import { acceptProjectWorkspaces, changeProject, ProjectSync, readProjects, removeProject, subscribeProjects, type ProjectConnection, type ProjectSnapshot } from "./project-store.js";
import { SidebarUnreadFilter } from "./SidebarLayoutSwitch.js";
import { latestTeamworkRun } from "./teamwork/run-attention.js";
import { sidebarReminders } from "./teamwork/sidebar-reminders.js";
import { teamworkRuntime } from "./teamwork/runtime-manager.js";
import { TeamworkFlowGlyph } from "./teamwork/TeamworkEntryIcon.js";
import type { TeamworkListSource, useTeamworkSidebarLists } from "./teamwork/TeamworkList.js";
import "./projects.css";

/** What was just created from a project's 新建 belongs to that project. */
export function addCreatedToProject(projectId: string, item: ProjectItem): boolean {
  let atLimit = false;
  changeProject(projectId, old => {
    const next = addToProject(old, [item]);
    atLimit = !next;
    return next ?? old;
  });
  return !atLimit;
}

export type ProjectCreation = "direct" | "group" | "teamwork";
/** What the projects sidebar and page need from the window: every Host, what is open, and how to open things. */
export type ProjectsControl = {
  /** Hosts in the chosen Host filter; `allHosts` ignores it. */
  hosts: ProjectHost[];
  allHosts: ProjectHost[];
  /** The Host on this computer, in the desktop App. */
  localHostKey: string;
  sources: readonly TeamworkListSource[];
  lists: ReturnType<typeof useTeamworkSidebarLists>["lists"];
  /** The project shown on the page, and whether the page is showing. */
  project?: string;
  pageOpen: boolean;
  showPage: (projectId: string | undefined) => void;
  current?: { hostId: string; conversationId: string };
  /** `draft` goes into the message box, after anything already written there. */
  openConversation: (hostId: string, conversationId: string, draft?: string) => void;
  openTeamwork: (source: TeamworkListSource, workflowId: string) => void;
  create: (kind: ProjectCreation, projectId: string, draft?: string) => void;
  canCreateTeamwork: boolean;
  /** The Host filter shared with the other lists. */
  controls: ReactNode;
};

const ITEMS_IN_SIDEBAR = 8, ROWS_ABOVE_WORK = 8, NO_REPOSITORIES: string[] = [], OPEN_KEY = "tarobird-projects-open", WORKSPACES_MS = 5 * 60_000;

/** Keeps opted-in Hosts synchronized and reads workspace details while the project view is visible. */
export function ProjectUpdates({ connections, workspaceHosts }: { connections: ProjectConnection[]; workspaceHosts?: ProjectHost[] }) {
  const known = useRef(connections);
  if (known.current.length !== connections.length || known.current.some((connection, index) => connection !== connections[index])) known.current = connections;
  const stable = known.current;
  useEffect(() => { const sync = new ProjectSync(stable); return () => sync.close(); }, [stable]);
  return <>{workspaceHosts?.map(host => <WorkspaceUpdates key={host.publicKey} host={host}/>)}</>;
}
function WorkspaceUpdates({ host: { connection, publicKey, conversations, bots } }: { host: ProjectHost }) {
  const available = useSyncExternalStore(listener => connection.subscribe(listener), () => connection.projectsAvailable, () => false);
  // Anything that can change which folder a conversation works in.
  const folders = conversations.map(chat => `${chat.id}:${chat.archived ? 1 : 0}:${chat.workspacePath ?? ""}:${chat.extraWorkspacePaths?.join("|") ?? ""}`).join("\n") + bots.map(bot => `${bot.id}:${bot.workspacePath ?? ""}`).join("\n");
  useEffect(() => {
    if (!available) return;
    let alive = true;
    const read = () => { void connection.projectWorkspaces().then(found => { if (alive) acceptProjectWorkspaces(publicKey, found); }, () => undefined); };
    const first = setTimeout(read, 150), timer = setInterval(read, WORKSPACES_MS);
    return () => { alive = false; clearTimeout(first); clearInterval(timer); };
  }, [available, connection, publicKey, folders]);
  return null;
}

function workflowsOf({ sources, lists }: ProjectsControl): ProjectWorkflow[] {
  const now = Date.now();
  return sources.flatMap(source => {
    const list = lists[source.target.key];
    if (!list || list.connection !== source.target.connection || !source.target.remote) return [];
    return list.workflows.map(workflow => {
      const latest = latestTeamworkRun(workflow.latestRun, teamworkRuntime.getRun(source.target, workflow.id));
      return { source, workflow: { ...workflow, latestRun: latest }, status: sidebarReminders(source.target.key, workflow, latest, now).status };
    });
  });
}
/** A running Teamwork reports its steps here before the saved list has them. */
let teamworkTick = 0;
const subscribeTeamwork = (listener: () => void) => teamworkRuntime.subscribe(() => { teamworkTick++; listener(); });
/** The list and the page show the same projects, so one of them builds what both use. */
let built: { control: ProjectsControl; snapshot: ProjectSnapshot; tick: number; candidates: ProjectEntry[]; projects: ProjectView[] } | undefined;
function useProjects(control: ProjectsControl) {
  const snapshot = useSyncExternalStore(subscribeProjects, readProjects, readProjects);
  const tick = useSyncExternalStore(subscribeTeamwork, () => teamworkTick, () => teamworkTick);
  if (built?.control !== control || built.snapshot !== snapshot || built.tick !== tick) {
    const candidates = projectCandidates(control.hosts, workflowsOf(control));
    built = { control, snapshot, tick, candidates, projects: buildProjects(snapshot, candidates, control.hosts) };
  }
  return built;
}

export function stateLabel(state: AgentState): string {
  return state === "ask" ? t("待处理") : state === "working" ? t("工作中") : state === "failed" ? t("回复失败") : state === "done" ? t("已完成") : t("空闲");
}
export function StateMark({ state }: { state: AgentState }) {
  return state === "idle" ? null : <i className="project-state-mark" data-state={state} aria-hidden="true">{state === "working" && <BusyMark size={15}/>}</i>;
}
/** One group; the shared text is the plural heading in English. */
const groupLabel = () => getLocale() === "en" ? "Group" : t("群组");
export function kindLabel(entry: ProjectEntry): string | undefined {
  return entry.kind === "group" ? groupLabel() : entry.kind === "teamwork" ? "TeamWork" : undefined;
}
export function hostLabel(entry: ProjectEntry): string { return entry.online ? entry.hostName : t("{0} · 离线", entry.hostName); }

export function EntryPicture({ entry, hosts, size }: { entry: ProjectEntry; hosts: readonly ProjectHost[]; size: number }) {
  const host = hosts.find(host => host.id === entry.hostId);
  if (!entry.row || !host) return <span className="project-flow" style={{ width: size, height: size }}><TeamworkFlowGlyph size={Math.round(size * .5)}/></span>;
  return <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}>
    <span className="project-picture"><ConversationAvatar conversation={entry.row.conversation} size={size}/></span>
  </AvatarProvider>;
}
function openEntry(control: ProjectsControl, entry: ProjectEntry, filter?: InboxFilter): void {
  if (entry.teamwork) control.openTeamwork(entry.teamwork.source, entry.item.id);
  else if (filter === "pending" && entry.row?.attention[0]) control.openConversation(entry.hostId, entry.row.attention[0].conversationId);
  else control.openConversation(entry.hostId, entry.row!.unreadTarget);
}
const isCurrent = (control: ProjectsControl, entry: ProjectEntry) => !control.pageOpen && entry.kind !== "teamwork"
  && control.current?.hostId === entry.hostId && (control.current.conversationId === entry.item.id
    || !!control.hosts.find(host => host.id === entry.hostId)?.conversations.some(chat => chat.id === control.current!.conversationId && chat.parentId === entry.item.id));

function readOpen(): Set<string> {
  try { const value: unknown = JSON.parse(localStorage.getItem(OPEN_KEY) ?? "[]"); return new Set(Array.isArray(value) ? value.filter(id => typeof id === "string") : []); } catch { return new Set(); }
}
// Each Host's workspace has its own copy of the sidebar; moving between Hosts keeps what is typed and unfolded.
let view: { open: Set<string>; query: string; filter?: InboxFilter; inactive: boolean } | undefined;
const viewListeners = new Set<() => void>();
const readView = () => view ??= { open: readOpen(), query: "", inactive: false };
function changeView(change: Partial<NonNullable<typeof view>>): void {
  view = { ...readView(), ...change };
  if (change.open) try { localStorage.setItem(OPEN_KEY, JSON.stringify([...change.open])); } catch { /* Unfolded in this window only. */ }
  for (const listener of [...viewListeners]) listener();
}
const unfold = (...ids: string[]) => changeView({ open: new Set([...readView().open, ...ids]) });
const subscribeView = (listener: () => void) => { viewListeners.add(listener); return () => { viewListeners.delete(listener); }; };

/** The list column in 按项目: the search, the filters and every project with what belongs to it. */
export function ProjectSidebar({ control }: { control: ProjectsControl }) {
  useLocale();
  const { open, query, filter, inactive } = useSyncExternalStore(subscribeView, readView, readView);
  const { projects } = useProjects(control);
  const conversations = useProjectConversationMenu(control.hosts);
  const [picking, setPicking] = useState(false);
  const [expandedMatches, setExpandedMatches] = useState<string[]>([]);
  const narrowed = !!filter || !!query.trim();
  const listed = filterProjects(projects, filter, query), sections = projectSections(listed);
  const fold = (id: string, unfolded: boolean) => { const next = new Set(open); if (unfolded) next.add(id); else next.delete(id); changeView({ open: next }); };
  const several = control.allHosts.length > 1;
  const list = (items: ProjectView[]) => items.map(project => {
    const unfolded = narrowed || open.has(project.id), selected = control.pageOpen && control.project === project.id;
    // Opening the full project page would discard the sidebar filter.
    const shown = filter && expandedMatches.includes(project.id) ? project.entries : project.entries.slice(0, ITEMS_IN_SIDEBAR);
    return <section key={project.id} className="project-group" data-project-id={project.id} aria-label={project.name}>
      <div className="project-group-head" data-current={selected || undefined}>
        <button type="button" className="project-fold" aria-expanded={unfolded} disabled={narrowed || !project.entries.length} aria-label={unfolded ? t("收起「{0}」", project.name) : t("展开「{0}」", project.name)} onClick={() => fold(project.id, !unfolded)}><ChevronRight size={14} aria-hidden="true"/></button>
        <button type="button" className="project-group-name" aria-current={selected ? "page" : undefined} title={project.repositories.join("\n") || project.name} onClick={() => { unfold(project.id); control.showPage(project.id); }}>
          <strong>{project.name}</strong>
          {!narrowed && project.asking ? <span className="project-asking" aria-label={t("{0} 项待处理", project.asking)}>{project.asking}</span> : <span className="project-count">{project.entries.length}</span>}
        </button>
      </div>
      {unfolded && shown.length > 0 && <ul className="project-group-items">{shown.map(entry => <li key={entry.key} data-host-id={entry.hostId}>
        <button type="button" className="project-item" {...conversations.bind(entry)} data-item={entry.key} data-conversation-id={entry.kind === "teamwork" ? undefined : entry.item.id} aria-current={isCurrent(control, entry) ? "page" : undefined} onClick={() => openEntry(control, entry, filter)}>
          <EntryPicture entry={entry} hosts={control.hosts} size={28}/>
          <span className="project-item-copy"><span>{entry.title}</span><small>{[kindLabel(entry), several ? hostLabel(entry) : entry.kind === "direct" ? entry.row?.botNames.join("、") : undefined].filter(Boolean).join(" · ")}</small></span>
          <StateMark state={entry.state}/>{entry.state !== "idle" && <span className="screen-reader-only">{stateLabel(entry.state)}</span>}
        </button></li>)}
        {project.entries.length > shown.length && <li><button type="button" className="project-more" onClick={() => filter ? setExpandedMatches(ids => [...ids, project.id]) : control.showPage(project.id)}>{t("查看全部 {0} 个", project.entries.length)}</button></li>}
      </ul>}
    </section>;
  });
  return <>
    {control.controls}
    <div className="project-search-row">
      <div className="search-box sidebar-find"><Search size={16}/><input aria-label={t("查找项目或对话")} placeholder={t("查找项目或对话…")} maxLength={256} value={query} onChange={event => changeView({ query: event.target.value })}
        onKeyDown={event => { if (event.key === "Escape" && query && !event.nativeEvent.isComposing) { event.preventDefault(); event.stopPropagation(); changeView({ query: "" }); } }}/>
        {query && <button type="button" className="icon-button" aria-label={t("清除查找")} onClick={() => changeView({ query: "" })}><X size={14}/></button>}</div>
      <button type="button" className="icon-button project-add" aria-label={t("添加项目")} title={t("添加项目")} onClick={() => setPicking(true)}><Plus size={15}/></button>
    </div>
    <SidebarUnreadFilter label={t("筛选项目")} filter={filter} {...projectFilterTotals(projects)} change={filter => { setExpandedMatches([]); changeView({ filter }); }}/>
    <div className="host-directory"><nav className="project-list" aria-label={t("项目")}>
      {sections.pinned.length > 0 && <><h3>{t("置顶")}</h3>{list(sections.pinned)}</>}
      {sections.recent.length > 0 && <><h3>{t("最近")}</h3>{list(sections.recent)}</>}
      {sections.inactive.length > 0 && <><button type="button" className="project-inactive" aria-expanded={narrowed || inactive} disabled={narrowed} onClick={() => changeView({ inactive: !inactive })}><ChevronRight size={13} aria-hidden="true"/>{t("不活跃 {0}", sections.inactive.length)}</button>{(narrowed || inactive) && list(sections.inactive)}</>}
      {!listed.length && <p className="empty-sidebar">{projects.length ? t("没有符合的项目或对话") : t("还没有项目")}</p>}
      {!projects.length && <button type="button" className="project-first" onClick={() => setPicking(true)}>{t("选择仓库")}</button>}
    </nav></div>
    {conversations.overlay}
    {picking && <RepositoryDialog hosts={control.allHosts} close={() => setPicking(false)} added={ids => { setPicking(false); changeView({ query: "", filter: undefined }); unfold(...ids); if (ids[0]) control.showPage(ids[0]); }}/>}
  </>;
}

const TABS = ["all", "direct", "group", "teamwork"] as const;

/** The main area in 按项目: one project with its conversations, groups and Teamwork from every Host. */
export function ProjectPage({ control, sidebarToggle }: { control: ProjectsControl; sidebarToggle?: ReactNode }) {
  const locale = useLocale();
  useLocalDay();
  const { projects, candidates } = useProjects(control);
  const conversations = useProjectConversationMenu(control.allHosts);
  const [shownTab, setTab] = useState<typeof TABS[number] | "files">("all");
  const tab = shownTab === "files" ? "all" : shownTab;
  const [menu, setMenu] = useState<"new" | "project" | string>();
  const [dialog, setDialog] = useState<"pick" | "repositories" | "add" | "rename" | "remove">();
  const [exclusionLimit, setExclusionLimit] = useState(false);
  const newTrigger = useRef<HTMLButtonElement>(null), projectTrigger = useRef<HTMLButtonElement>(null), rowTrigger = useRef<HTMLButtonElement>(null), id = useId();
  const project = projects.find(item => item.id === control.project) ?? projects.find(item => item.pinned) ?? projects[0];
  const [allRows, setAllRows] = useState(false);
  useEffect(() => { setTab("all"); setMenu(undefined); setDialog(undefined); setExclusionLimit(false); }, [project?.id]);
  useEffect(() => setAllRows(false), [project?.id, tab]);
  const github = useProjectWork(project?.repositories ?? NO_REPOSITORIES, control.allHosts);
  // Without a choice the first project shows; the list marks it too.
  const { showPage } = control, unmarked = project && control.project !== project.id ? project.id : undefined;
  const show = useRef(showPage); show.current = showPage;
  useEffect(() => { if (unmarked) show.current(unmarked); }, [unmarked]);
  if (!project) return <main className="project-page" aria-label={t("项目")}>
    <header className="project-page-head">{sidebarToggle}</header>
    <div className="project-welcome"><GithubIcon size={34} strokeWidth={1.5}/><h1>{t("按 GitHub 项目整理对话")}</h1><p>{t("选好仓库，在它的文件夹里工作的对话会自动归到一起，也可以手动加入群组和 TeamWork。")}</p>
      <button type="button" className="primary" onClick={() => setDialog("pick")}>{t("选择仓库")}</button></div>
    {dialog === "pick" && <RepositoryDialog hosts={control.allHosts} close={() => setDialog(undefined)} added={ids => { setDialog(undefined); unfold(...ids); if (ids[0]) control.showPage(ids[0]); }}/>}
  </main>;
  // Files come from the repositories' checkouts, so a project without one has none.
  const files = shownTab === "files" && project.repositories.length > 0;
  const count = (kind: typeof TABS[number]) => kind === "all" ? project.entries.length : project.entries.filter(entry => entry.kind === kind).length;
  const matching = tab === "all" ? project.entries : project.entries.filter(entry => entry.kind === tab);
  const withWork = github.offered && project.repositories.length > 0;
  // A long list must not push what is open on GitHub out of sight.
  const rows = withWork && !allRows && matching.length > ROWS_ABOVE_WORK + 1 ? matching.slice(0, ROWS_ABOVE_WORK) : matching;
  const work = openWork(project.repositories, github.snapshot, control.allHosts), pullsOf = new Map<string, PullRow[]>();
  for (const pull of work.pulls) if (pull.owner) pullsOf.set(pull.owner.item, [...pullsOf.get(pull.owner.item) ?? [], pull]);
  const chosen = project.entries.find(entry => entry.key === menu);
  const close = () => setMenu(undefined);
  const remove = (item: ProjectItem) => {
    let atLimit = false;
    changeProject(project.id, old => {
      const next = takeFromProject(old, item);
      atLimit = !next;
      return next ?? old;
    });
    setExclusionLimit(atLimit);
  };
  return <main className="project-page" aria-label={project.name} data-project-id={project.id}>
    <header className="project-page-head">{sidebarToggle}
      <h1>{project.name}</h1>
      <div className="project-repositories">{project.repositories.map(name => <a key={name} href={`https://github.com/${name}`} target="_blank" rel="noopener noreferrer" title={name}>{project.repositories.length === 1 ? name : name.split("/")[1]}</a>)}</div>
      <div className="project-page-actions">
        <button ref={newTrigger} type="button" className="primary" aria-expanded={menu === "new"} aria-controls={menu === "new" ? `${id}-new` : undefined} onClick={() => setMenu(menu === "new" ? undefined : "new")}><Plus size={16} aria-hidden="true"/>{t("新建")}</button>
        <DesktopMenu id={`${id}-new`} label={t("新建")} open={menu === "new"} close={close} trigger={newTrigger} placement="down-end">
          <button type="button" onClick={() => control.create("direct", project.id)}><MessageSquarePlus size={16} aria-hidden="true"/>{t("新对话")}</button>
          <button type="button" onClick={() => control.create("group", project.id)}><Users size={16} aria-hidden="true"/>{t("新群组")}</button>
          {control.canCreateTeamwork && <button type="button" onClick={() => control.create("teamwork", project.id)}><TeamworkFlowGlyph size={16}/>{t("新 TeamWork")}</button>}
          <hr/><button type="button" onClick={() => setDialog("add")}><Link2 size={16} aria-hidden="true"/>{t("加入已有的…")}</button>
        </DesktopMenu>
        <button ref={projectTrigger} type="button" className="icon-button" aria-label={t("项目选项")} title={t("项目选项")} aria-expanded={menu === "project"} aria-controls={menu === "project" ? `${id}-project` : undefined} onClick={() => setMenu(menu === "project" ? undefined : "project")}><Ellipsis size={18}/></button>
        <DesktopMenu id={`${id}-project`} label={t("项目选项")} open={menu === "project"} close={close} trigger={projectTrigger} placement="down-end">
          <button type="button" onClick={() => changeProject(project.id, old => ({ ...old, pinned: !old.pinned }))}>{project.pinned ? <PinOff size={16} aria-hidden="true"/> : <Pin size={16} aria-hidden="true"/>}{project.pinned ? t("取消置顶") : t("置顶")}</button>
          <button type="button" onClick={() => setDialog("rename")}><Pencil size={16} aria-hidden="true"/>{t("重命名")}</button>
          <button type="button" onClick={() => setDialog("repositories")}><GithubIcon size={16}/>{t("管理仓库…")}</button>
          <hr/><button type="button" className="danger" onClick={() => setDialog("remove")}><Trash2 size={16} aria-hidden="true"/>{t("移除项目…")}</button>
        </DesktopMenu>
      </div>
    </header>
    {exclusionLimit && <div className="project-dialog-note" role="alert">{t("排除项已达 {0} 项，未能移出。重新加入一项后可再试。", PROJECT_ITEMS_LIMIT)} <button type="button" onClick={() => setExclusionLimit(false)}>{t("关闭")}</button></div>}
    <div className="project-tabs" role="group" aria-label={t("显示")}>{TABS.map(kind => <button key={kind} type="button" aria-pressed={!files && tab === kind} onClick={() => setTab(kind)}>{kind === "all" ? t("全部") : kind === "direct" ? t("对话") : kind === "group" ? t("群组") : "TeamWork"}<span>{count(kind)}</span></button>)}
      {project.repositories.length > 0 && <button type="button" aria-pressed={files} onClick={() => setTab("files")}>{t("文件")}</button>}</div>
    {files && <ProjectFiles key={project.id} project={project} hosts={control.allHosts} localHostKey={control.localHostKey} open={control.openConversation} start={draft => control.create("direct", project.id, draft)}/>}
    {files ? null : rows.length > 0 ? <ul className="project-rows" data-pulls={rows.some(entry => pullsOf.has(entry.key)) || undefined}>{rows.map(entry => <li key={entry.key} data-item={entry.key} data-state={entry.state}>
      <button type="button" className="project-row" {...conversations.bind(entry)} onClick={() => openEntry(control, entry)}>
        <EntryPicture entry={entry} hosts={control.hosts} size={36}/>
        <span className="project-row-copy"><span className="project-row-title"><strong>{entry.title}</strong>{kindLabel(entry) && <em>{kindLabel(entry)}</em>}</span>{entry.teamwork ? <WorkflowSteps teamwork={entry.teamwork}/> : <small>{entry.row!.preview || entry.row!.botNames.join("、")}</small>}</span>
        <RowPulls pulls={pullsOf.get(entry.key) ?? []}/>
        <span className="project-row-host">{hostLabel(entry)}</span>
        <span className="project-row-state" data-state={entry.state}><StateMark state={entry.state}/>{stateLabel(entry.state)}</span>
        <time>{formatRowTime(entry.at, locale)}</time>
      </button>
      <button ref={menu === entry.key ? rowTrigger : undefined} type="button" className="icon-button project-row-more" aria-label={t("「{0}」的选项", entry.title)} aria-expanded={menu === entry.key} onClick={event => { rowTrigger.current = event.currentTarget; setMenu(menu === entry.key ? undefined : entry.key); }}><Ellipsis size={16}/></button>
      {chosen?.key === entry.key && <DesktopMenu id={`${id}-row`} label={t("「{0}」的选项", entry.title)} open close={close} trigger={rowTrigger} placement="down-end"><button type="button" onClick={() => remove(entry.item)}><X size={16} aria-hidden="true"/>{t("移出项目")}</button></DesktopMenu>}
    </li>)}{rows.length < matching.length && <li className="project-rows-more"><button type="button" onClick={() => setAllRows(true)}>{t("查看全部 {0} 个", matching.length)}</button></li>}</ul> : <div className="project-empty"><p>{tab === "all" ? t("还没有内容。在这些仓库的文件夹里工作的对话会自动出现，也可以加入已有的。") : t("这里还没有内容。")}</p>
      <button type="button" onClick={() => setDialog("add")}>{t("加入已有的…")}</button></div>}
    {conversations.overlay}
    {withWork && !files && <ProjectWork bind={conversations.bind} key={project.id} project={project} work={work} snapshot={github.snapshot} loading={github.loading} retry={github.retry}
      picture={entry => <EntryPicture entry={entry} hosts={control.hosts} size={24}/>} hostLabel={hostLabel} open={control.openConversation} start={draft => control.create("direct", project.id, draft)}/>}
    {dialog === "repositories" && <RepositoryDialog hosts={control.allHosts} project={project} close={() => setDialog(undefined)} added={() => setDialog(undefined)}/>}
    {dialog === "add" && <AddToProjectDialog bind={conversations.bind} project={project} candidates={candidates} kind={kindLabel} picture={entry => <EntryPicture entry={entry} hosts={control.hosts} size={28}/>} close={() => setDialog(undefined)}/>}
    {dialog === "rename" && <RenameDialog project={project} close={() => setDialog(undefined)}/>}
    {dialog === "remove" && <CreationDialog title={t("移除项目「{0}」？", project.name)} closeLabel={t("取消")} showHost={false} close={() => setDialog(undefined)}><p>{t("只移除这个分组。对话、群组、TeamWork 和 GitHub 上的仓库都不受影响。")}</p>
      <div className="project-dialog-actions"><button type="button" onClick={() => setDialog(undefined)}>{t("取消")}</button><button type="button" className="danger" onClick={() => { removeProject(project.id); setDialog(undefined); control.showPage(undefined); }}>{t("移除项目")}</button></div></CreationDialog>}
  </main>;
}

/** One mark per step, then the step that is running or waiting. */
function WorkflowSteps({ teamwork: { workflow, status } }: { teamwork: ProjectWorkflow }) {
  const states = workflow.nodes.map(node => workflow.latestRun?.nodeStates[node.id]?.status ?? "idle");
  const done = states.filter(state => state === "completed").length;
  const step = status.node?.conversationTitle || status.node?.botName;
  return <small className="project-steps"><span aria-hidden="true">{states.slice(0, 10).map((state, index) => <i key={index} data-state={state}/>)}</span>{t("{0}/{1} 步", done, states.length)}{step && ` · ${step}`}</small>;
}

function RenameDialog({ project, close }: { project: ProjectView; close: () => void }) {
  const [name, setName] = useState(project.name), input = useRef<HTMLInputElement>(null);
  const value = name.trim();
  return <CreationDialog title={t("重命名项目")} closeLabel={t("取消")} showHost={false} close={close} initialFocus={input}>
    <form onSubmit={event => { event.preventDefault(); if (!value) return; if (value !== project.name) changeProject(project.id, old => ({ ...old, name: value })); close(); }}>
      <label>{t("名称")}<input ref={input} value={name} maxLength={80} onChange={event => setName(event.target.value)} onFocus={event => event.target.select()}/></label>
      <div className="project-dialog-actions"><button type="button" onClick={close}>{t("取消")}</button><button type="submit" className="primary" disabled={!value}>{t("保存")}</button></div>
    </form></CreationDialog>;
}
