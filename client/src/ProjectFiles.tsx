import { Check, ChevronDown, Folder, FolderOpen, MessageSquarePlus } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { ProjectFolder } from "../../src/client-protocol/projects.js";
import { AvatarProvider, ConversationAvatar } from "./Avatar.js";
import { BusyMark } from "./BusyMark.js";
import { DesktopMenu, DesktopMenuPortalContext } from "./DesktopMenu.js";
import { t } from "./i18n.js";
import { projectItemKey, type ProjectHost, type ProjectView } from "./project-model.js";
import { WorkspaceFilesPanel, type FilesNavigation } from "./WorkspaceFilesPanel.js";
import { formatWorkspaceFileMention } from "./workspace-files-meta.js";

type Found = { host: ProjectHost; folder: ProjectFolder; canOpen: boolean; key: string; at: number };
type Answer = { hostKey: string; folders: ProjectFolder[]; canOpen: boolean; failed?: boolean };

// For as long as the App runs: the folder chosen in each project, and where its tree was left.
const chosen = new Map<string, string>(), navigation = new Map<string, FilesNavigation>();
const NOTHING = () => undefined;

/** 文件 on a project's page: the checkouts of its repositories on every Host, their files, and the way into the file manager. */
export function ProjectFiles({ project, hosts, localHostKey, open, start }: {
  project: ProjectView; hosts: readonly ProjectHost[]; localHostKey: string;
  open: (hostId: string, conversationId: string, draft?: string) => void; start: (draft: string) => void;
}) {
  const id = useId();
  const [answers, setAnswers] = useState<{ project: string; list: Answer[] }>();
  const [attempt, setAttempt] = useState(0);
  const [folderKey, setFolderKey] = useState(() => chosen.get(project.id));
  const [menu, setMenu] = useState<"folder" | { path: string }>();
  const [problem, setProblem] = useState(false), [opening, setOpening] = useState(false);
  const trigger = useRef<HTMLElement>(null);

  const ready = hosts.filter(host => host.connection.projectFoldersAvailable);
  const outdated = hosts.filter(host => host.connection.projectsAvailable && !host.connection.projectFoldersAvailable);
  // A conversation that was added, moved to another folder or archived can change the answer.
  const scope = JSON.stringify([project.id, project.repositories, ready.map(host => [host.publicKey,
    host.conversations.map(chat => [chat.id, chat.archived, chat.workspacePath]), host.bots.map(bot => [bot.id, bot.workspacePath])])]);
  const asked = useRef({ ready, repositories: project.repositories }); asked.current = { ready, repositories: project.repositories };
  useEffect(() => {
    const controller = new AbortController(), { ready, repositories } = asked.current;
    const timer = setTimeout(() => {
      void Promise.all(ready.flatMap(host => repositories.map(async (repository): Promise<Answer> => {
        try { return { hostKey: host.publicKey, ...await host.connection.projectFolders(repository, controller.signal) }; }
        catch { return { hostKey: host.publicKey, folders: [], canOpen: false, failed: true }; }
      }))).then(list => { if (!controller.signal.aborted) setAnswers({ project: project.id, list }); });
    }, 100);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [scope, attempt, project.id]);

  const answered = answers?.project === project.id ? answers.list : undefined;
  const found = useMemo(() => {
    const times = new Map(project.entries.map(entry => [entry.key, entry.at]));
    const result = new Map<string, Found>();
    for (const answer of answered ?? []) {
      const host = hosts.find(host => host.publicKey === answer.hostKey);
      if (!host) continue;
      for (const folder of answer.folders) {
        const at = Math.max(0, ...folder.conversations.map(({ id }) => {
          const parent = host.conversations.find(chat => chat.id === id)?.parentId;
          return times.get(projectItemKey({ host: host.publicKey, kind: "conversation", id: parent ?? id })) ?? 0;
        }));
        const key = JSON.stringify([host.publicKey, folder.path]);
        result.set(key, { host, folder, canOpen: answer.canOpen, key, at });
      }
    }
    return [...result.values()].sort((a, b) => b.at - a.at || a.key.localeCompare(b.key));
  }, [answered, hosts, project.entries]);

  const current = found.find(item => item.key === folderKey) ?? found[0];
  // The order follows the latest activity. The folder being read stays, also when a message arrives in another one.
  const shown = current?.key;
  useEffect(() => { if (shown && !folderKey) { chosen.set(project.id, shown); setFolderKey(shown); } }, [shown, folderKey, project.id]);
  useEffect(() => { setProblem(false); setMenu(undefined); }, [shown]);

  if (!current) return <div className="project-files"><div className="project-files-note" role="status">
    {!answered ? <><BusyMark size={16}/><p>{t("正在找这个项目的文件夹…")}</p></>
      : answered.some(answer => answer.failed) ? <><p>{t("暂时读不到这个项目的文件夹。")}</p><button type="button" onClick={() => { setAnswers(undefined); setAttempt(old => old + 1); }}>{t("重试")}</button></>
        : outdated.length ? <p>{t("{0} 上的 TaroBird 需要更新，才能在这里看文件。", outdated.map(host => host.name).join("、"))}</p>
          : <p>{t("还没有对话在这个项目的文件夹里工作。在那里开一个对话后，文件会出现在这里。")}</p>}
  </div></div>;

  const { host, folder } = current;
  // A managed Bot's folder can be read while the Bot is off; another Bot has to be running.
  const reader = folder.conversations.find(({ botId }) => host.bots.some(bot => bot.id === botId && (bot.managed || bot.online))) ?? folder.conversations[0]!;
  const people = folder.conversations.flatMap(({ id }) => host.conversations.find(chat => chat.id === id && !chat.archived && !chat.hidden) ?? []);
  const show = (next: typeof menu, from: HTMLElement) => { trigger.current = from; setMenu(next); };
  const openFolder = async () => {
    setOpening(true); setProblem(false);
    try { await host.connection.openWorkspaceFolder(reader.id, reader.botId); } catch { setProblem(true); } finally { setOpening(false); }
  };
  const label = <><Folder size={15} aria-hidden="true"/><strong>{folder.name}</strong><small>{host.name}</small></>;
  return <div className="project-files">
    {problem && <p className="project-files-problem" role="alert">{t("没能打开文件夹，请确认它还在原来的位置。")}</p>}
    <WorkspaceFilesPanel key={current.key} id={`${id}-files`} connection={host.connection} conversationId={reader.id} botId={reader.botId} navigation={navigation}
      visible phone={false} turnVersion={0} onClose={NOTHING} onMentionFile={(path, from) => show({ path }, from)} page={{
        start: found.length > 1
          ? <button type="button" className="project-files-folder" title={folder.path} aria-label={t("文件夹：{0}", `${folder.name} · ${host.name}`)} aria-expanded={menu === "folder"} aria-controls={menu === "folder" ? `${id}-menu` : undefined}
              onClick={event => menu === "folder" ? setMenu(undefined) : show("folder", event.currentTarget)}>{label}<ChevronDown size={13} aria-hidden="true"/></button>
          : <span className="project-files-folder" title={folder.path}>{label}</span>,
        // The Host opens the window on its own screen, so only this computer's Host offers it.
        end: current.canOpen && host.publicKey === localHostKey && <button type="button" className="project-files-open" disabled={opening} title={folder.path} onClick={() => void openFolder()}><FolderOpen size={15} aria-hidden="true"/>{t("打开文件夹")}</button>,
      }}/>
    <DesktopMenuPortalContext.Provider value>
      {menu === "folder" && <DesktopMenu id={`${id}-menu`} className="project-files-menu" label={t("选择文件夹")} open close={() => setMenu(undefined)} trigger={trigger} placement="down-start">
        {found.map(item => <button key={item.key} type="button" aria-pressed={item === current} title={item.folder.path} onClick={() => { chosen.set(project.id, item.key); setFolderKey(item.key); }}>
          <Folder size={16} aria-hidden="true"/><span className="project-files-choice"><span>{item.folder.name}</span><small>{item.host.name} · {item.folder.path}</small></span>{item === current && <Check size={15} aria-hidden="true"/>}</button>)}
      </DesktopMenu>}
      {typeof menu === "object" && <DesktopMenu id={`${id}-menu`} className="project-assign" label={t("引用给 Bot")} open close={() => setMenu(undefined)} trigger={trigger} placement="down-end" restoreFocusOnSelect={false}>
        {people.length > 0 && <><p className="desktop-menu-heading">{t("交给在这个文件夹里的对话")}</p>
          {people.map(chat => <button key={chat.id} type="button" data-item={chat.id} onClick={() => open(host.id, chat.id, `${formatWorkspaceFileMention(menu.path)} `)}>
            <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}><span className="project-picture"><ConversationAvatar conversation={host.conversations.find(parent => parent.id === chat.parentId) ?? chat} size={24}/></span></AvatarProvider>
            <span className="desktop-menu-label">{chat.title}</span></button>)}<hr/></>}
        {/* Another Bot may work elsewhere, so a new conversation gets the whole path. */}
        <button type="button" onClick={() => start(`${formatWorkspaceFileMention(`${folder.path}/${menu.path}`)} `)}><MessageSquarePlus size={16} aria-hidden="true"/><span className="desktop-menu-label">{t("新开对话…")}</span><span className="desktop-menu-value">{t("选主机和 Bot")}</span></button>
      </DesktopMenu>}
    </DesktopMenuPortalContext.Provider>
  </div>;
}
