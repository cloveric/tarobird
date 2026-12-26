import { Search } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { isProject, PROJECT_ITEMS_LIMIT, PROJECTS_LIMIT, sameRepository, type ProjectRepositories, type ProjectRepository } from "../../src/client-protocol/projects.js";
import { formatRowTime } from "./conversation-inbox.js";
import type { ProjectConversationBindings } from "./ProjectConversationMenu.js";
import { ProjectGitHub } from "./ProjectGitHub.js";
import { CreationDialog } from "./CreationDialog.js";
import { HubHttpError } from "./http-error.js";
import { t, useLocale } from "./i18n.js";
import { addToProject, editProjectRepositories, usedRepositories, type ProjectEntry, type ProjectHost, type ProjectView } from "./project-model.js";
import { changeProject, readProjects, saveProject, subscribeProjects } from "./project-store.js";

const ROWS = 200, REPOSITORIES_LIMIT = 50;
type HostRepositories = { host: ProjectHost; value?: ProjectRepositories; error?: string };

/** Pick repositories: new projects from the list, or (with `project`) the repositories of one project.
 * The list comes from the GitHub CLI signed in on the Hosts; TaroBird never sees its token. */
export function RepositoryDialog({ hosts, project, close, added, phone = false }: { phone?: boolean; hosts: ProjectHost[]; project?: ProjectView; close: () => void; added: (projectIds: string[]) => void }) {
  const locale = useLocale();
  const snapshot = useSyncExternalStore(subscribeProjects, readProjects, readProjects);
  const [answers, setAnswers] = useState<HostRepositories[]>([]), [loading, setLoading] = useState(true), [attempt, setAttempt] = useState(0);
  const [query, setQuery] = useState(""), [owner, setOwner] = useState<string>(), [hidden, setHidden] = useState(false), [together, setTogether] = useState(false);
  const [initial] = useState(() => [...project?.repositories ?? []]);
  const [selection, setChosen] = useState<string[]>(initial);
  const search = useRef<HTMLInputElement>(null);
  // The picker can open before a paired Host has supplied its directory or capabilities.
  // Observe the set of usable Hosts without resetting the user's choices on reconnect.
  const available = () => hosts.filter(host => host.connection.projectsAvailable);
  const ready = useSyncExternalStore(listener => {
    const stops = hosts.map(host => host.connection.subscribe(listener));
    return () => { for (const stop of stops) stop(); };
  }, () => available().map(host => host.publicKey).join("\n"), () => "");
  const latest = useRef(available); latest.current = available;
  useEffect(() => {
    let alive = true;
    const reachable = latest.current();
    setLoading(true); setAnswers([]);
    void Promise.all(reachable.map(host => host.connection.projectRepositories().then((value): HostRepositories => ({ host, value }),
      (error: unknown): HostRepositories => ({ host, error: error instanceof HubHttpError ? error.code ?? "failed" : "failed" })).then(answer => { if (alive) setAnswers(old => [...old, answer].sort((a, b) => reachable.indexOf(a.host) - reachable.indexOf(b.host))); })))
      .then(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [ready, attempt]);

  const repositories = new Map<string, ProjectRepository>();
  for (const { value } of answers) for (const repository of value?.repositories ?? []) repositories.set(repository.name.toLowerCase(), repository);
  const used = usedRepositories(snapshot, hosts);
  // Without a signed-in GitHub CLI, the repositories conversations already work in can still be picked.
  for (const [key, item] of used) if (!repositories.has(key)) repositories.set(key, { name: item.name, fork: false, archived: false, private: false, pushedAt: 0 });
  for (const name of project?.repositories ?? []) if (!repositories.has(name.toLowerCase())) repositories.set(name.toLowerCase(), { name, fork: false, archived: false, private: false, pushedAt: 0 });
  const logins = new Set(answers.flatMap(answer => answer.value?.login ? [answer.value.login] : []));
  const login = logins.size === 1 ? [...logins][0] : undefined;
  const ownerOf = (name: string) => name.split("/")[0]!;
  const owners = [...new Map([...(login ? [login] : []), ...[...repositories.values()].map(repository => ownerOf(repository.name))].map(name => [name.toLowerCase(), name])).values()];
  // The signed-in account first; "" stands for every owner.
  const shownOwner = owner === undefined ? (login && owners.length > 1 ? login : "") : owners.includes(owner) ? owner : "";
  const words = query.trim().toLowerCase();
  const inOwner = [...repositories.values()].filter(repository => !shownOwner || sameRepository(ownerOf(repository.name), shownOwner));
  const dormant = (repository: ProjectRepository) => (repository.fork || repository.archived) && !used.has(repository.name.toLowerCase());
  const matching = inOwner.filter(repository => words ? repository.name.toLowerCase().includes(words) : hidden || !dormant(repository));
  const time = (repository: ProjectRepository) => Math.max(repository.pushedAt, used.get(repository.name.toLowerCase())?.at ?? 0);
  const newest = (a: ProjectRepository, b: ProjectRepository) => time(b) - time(a) || a.name.localeCompare(b.name);
  const inUse = matching.filter(repository => used.has(repository.name.toLowerCase())).sort((a, b) => used.get(b.name.toLowerCase())!.count - used.get(a.name.toLowerCase())!.count || newest(a, b));
  const others = matching.filter(repository => !used.has(repository.name.toLowerCase())).sort(newest);
  const projects = snapshot.projects.filter(isProject);
  const taken = new Set(projects.filter(item => item.id !== project?.id).flatMap(item => item.repositories.map(name => name.toLowerCase())));
  // A different device may have linked a checked repository while the dialog was open.
  // Keep any pre-existing overlaps intact. Do not silently remove either project.
  const chosen = selection.filter(name => !taken.has(name.toLowerCase()) || initial.some(item => sameRepository(item, name)));
  const isChosen = (name: string) => chosen.some(item => sameRepository(item, name));
  const toggle = (name: string) => setChosen(old => old.some(item => sameRepository(item, name)) ? old.filter(item => !sameRepository(item, name)) : [...old, name]);
  const adding = together && chosen.length > 1 ? 1 : chosen.length, full = !project && projects.length + adding > PROJECTS_LIMIT;
  const repositoryLimit = project ? editProjectRepositories(project.repositories, initial, chosen).length > REPOSITORIES_LIMIT
    : together && chosen.length > REPOSITORIES_LIMIT;
  // List each connection separately. The owner filter above applies to the union of repositories.
  const problems = answers.filter(answer => answer.error).sort((a, b) =>
    Number(b.error === "github_cli_signed_out") - Number(a.error === "github_cli_signed_out"));
  const connected = answers.filter(answer => answer.value);
  const retry = () => setAttempt(old => old + 1);
  const submit = () => {
    if (full || repositoryLimit || (!project && !chosen.length)) return;
    // Re-render against the latest selection before accepting a concurrent update.
    if (readProjects() !== snapshot) return;
    if (project) {
      let saved = false;
      changeProject(project.id, old => {
        const repositories = editProjectRepositories(old.repositories, initial, chosen);
        if (repositories.length > REPOSITORIES_LIMIT) return old;
        saved = true;
        return repositories.length === old.repositories.length && repositories.every((name, index) => name === old.repositories[index])
          ? old : { ...old, repositories };
      });
      if (saved) added([project.id]);
      return;
    }
    const groups = together ? [chosen] : chosen.map(name => [name]);
    added(groups.map(names => {
      const id = `prj_${crypto.randomUUID().replaceAll("-", "")}`;
      saveProject({ id, name: names[0]!.split("/")[1]!.slice(0, 80), repositories: names, pinned: false, items: [], excluded: [] });
      return id;
    }));
  };
  const row = (repository: ProjectRepository) => {
    const { name } = repository, other = taken.has(name.toLowerCase()), count = used.get(name.toLowerCase())?.count ?? 0;
    return <li key={name.toLowerCase()}><label data-repository={name}><input type="checkbox" checked={other || isChosen(name)} disabled={other} onChange={() => toggle(name)}/>
      <strong>{shownOwner || owners.length < 2 ? name.split("/")[1] : name}</strong>{(repository.fork || repository.archived) && <em>{repository.archived ? t("已归档") : "Fork"}</em>}
      <span>{other ? t("已在项目中") : count > 0 ? t("{0} 个对话", count) : ""}</span><time>{formatRowTime(time(repository), locale)}</time></label></li>;
  };
  const dormantCount = words ? 0 : inOwner.filter(dormant).length;
  return <CreationDialog inlineHost={phone} className="project-dialog" title={project ? t("管理「{0}」的仓库", project.name) : t("选择要管理的仓库")} closeLabel={t("取消")} showHost={false} close={close} initialFocus={phone ? undefined : search}>
    <div className="project-dialog-search"><div className="search-box"><Search size={16}/><input ref={search} aria-label={t("搜索仓库")} placeholder={inOwner.length ? t("搜索 {0} 个仓库…", inOwner.length) : t("搜索仓库…")} maxLength={140} value={query} onChange={event => setQuery(event.target.value)}/></div>
      {owners.length > 1 && <select aria-label={t("仓库所有者")} value={shownOwner} onChange={event => setOwner(event.target.value)}><option value="">{t("全部所有者")}</option>{owners.map(name => <option key={name} value={name}>{name}</option>)}</select>}</div>
    <div className="project-dialog-list">
      {!loading && <>
        {connected.map(({ host }) => <p key={host.publicKey} className="project-dialog-note">{t("{0} 已连接 GitHub", host.name)}</p>)}
        {problems.map(({ host, error }) => <ProjectGitHub key={host.publicKey} source={{ host: host.name, publicKey: host.publicKey, code: error! }}/>)}
        {problems.length > 0 && <div className="project-gh"><button type="button" onClick={retry}>{t("重试")}</button></div>}
      </>}
      {inUse.length > 0 && <><h3>{t("已有对话在用")}</h3><ul>{inUse.slice(0, ROWS).map(row)}</ul></>}
      {others.length > 0 && <><h3>{words ? t("其他仓库") : t("最近更新")}</h3><ul>{others.slice(0, ROWS).map(row)}</ul></>}
      {loading && <p className="project-dialog-note" role="status"><BusyMark size={14}/>{t("正在读取 GitHub 仓库…")}</p>}
      {!ready && <p className="project-dialog-note">{hosts.some(host => host.connection.state.status === "online") ? t("主机更新到新版本后，就能从 GitHub 选择仓库。") : t("主机连接后，就能从 GitHub 选择仓库。")}</p>}
      {!loading && connected.length > 0 && !matching.length && <p className="project-dialog-note">{t("没有找到仓库")}</p>}
      {others.length > ROWS && <p className="project-dialog-note">{t("只列出前 {0} 个，请用搜索缩小范围。", ROWS)}</p>}
      {dormantCount > 0 && <p className="project-dialog-note">{hidden ? t("已显示归档和 Fork") : t("已隐藏归档和 Fork")} · <button type="button" onClick={() => setHidden(!hidden)}>{hidden ? t("隐藏") : t("显示")}</button></p>}
    </div>
    <footer className="project-dialog-foot">
      {!project && chosen.length > 1 && <label className="project-together"><input type="checkbox" checked={together} onChange={event => setTogether(event.target.checked)}/>{t("合为一个项目")}</label>}
      {full && <span role="alert">{t("最多 {0} 个项目", PROJECTS_LIMIT)}</span>}
      {repositoryLimit && <span role="alert">{t("一个项目最多关联 {0} 个仓库", REPOSITORIES_LIMIT)}</span>}
      <button type="button" onClick={close}>{t("取消")}</button>
      <button type="button" className="primary" disabled={full || repositoryLimit || !project && !chosen.length} onClick={submit}>{project ? t("保存") : chosen.length > 1 ? t("添加 {0} 个", chosen.length) : t("添加")}</button>
    </footer>
  </CreationDialog>;
}

/** Add conversations, groups and Teamwork that exist already, from any Host. */
export function AddToProjectDialog({ bind, project, candidates, kind, picture, close }: { bind: ProjectConversationBindings; project: ProjectView; candidates: readonly ProjectEntry[]; kind: (entry: ProjectEntry) => string | undefined; picture: (entry: ProjectEntry) => ReactNode; close: () => void }) {
  const locale = useLocale();
  const [query, setQuery] = useState(""), [chosen, setChosen] = useState<ReadonlySet<string>>(new Set()), search = useRef<HTMLInputElement>(null);
  const inside = new Set(project.entries.map(entry => entry.key)), words = query.trim().toLocaleLowerCase();
  const others = candidates.filter(entry => !inside.has(entry.key)).sort((a, b) => b.at - a.at);
  const listed = others.filter(entry => !words || [entry.title, entry.hostName, ...entry.row?.botNames ?? []].some(text => text.toLocaleLowerCase().includes(words)));
  const items = others.filter(entry => chosen.has(entry.key)).map(entry => entry.item), full = !addToProject(project, items);
  const toggle = (key: string) => setChosen(old => { const next = new Set(old); if (!next.delete(key)) next.add(key); return next; });
  const submit = () => {
    let saved = false;
    changeProject(project.id, old => {
      const next = addToProject(old, items);
      saved = !!next;
      return next ?? old;
    });
    if (saved) close();
  };
  return <CreationDialog className="project-dialog" title={t("加入「{0}」", project.name)} closeLabel={t("取消")} showHost={false} close={close} initialFocus={search}>
    <div className="project-dialog-search"><div className="search-box"><Search size={16}/><input ref={search} aria-label={t("查找对话、群组或 TeamWork")} placeholder={t("查找对话、群组或 TeamWork…")} maxLength={256} value={query} onChange={event => setQuery(event.target.value)}/></div></div>
    <div className="project-dialog-list">
      {listed.length > 0 ? <ul className="project-add-list">{listed.slice(0, ROWS).map(entry => <li key={entry.key}><label data-item={entry.key} {...bind(entry)}><input type="checkbox" checked={chosen.has(entry.key)} onChange={() => toggle(entry.key)}/>
        {picture(entry)}<strong>{entry.title}</strong>{kind(entry) && <em>{kind(entry)}</em>}<span>{entry.hostName}</span><time>{formatRowTime(entry.at, locale)}</time></label></li>)}</ul>
        : <p className="project-dialog-note">{others.length ? t("没有找到，换个关键词试试。") : t("没有可以加入的对话。")}</p>}
      {listed.length > ROWS && <p className="project-dialog-note">{t("只列出前 {0} 个，请用搜索缩小范围。", ROWS)}</p>}
    </div>
    <footer className="project-dialog-foot">{full && <span role="alert">{t("一个项目最多 {0} 项", PROJECT_ITEMS_LIMIT)}</span>}<button type="button" onClick={close}>{t("取消")}</button>
      <button type="button" className="primary" disabled={!items.length || full} onClick={submit}>{items.length > 1 ? t("加入 {0} 个", items.length) : t("加入项目")}</button></footer>
  </CreationDialog>;
}
