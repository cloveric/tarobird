import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { ProjectLinks, ProjectWork } from '../../src/client-protocol/projects.js';
import type { HubConnection } from './connection.js';
import { HubHttpError } from './http-error.js';

/** What is open on GitHub, by repository in lower case. One Host with a signed-in GitHub CLI is
 * enough for the lists; every Host says which of its conversations they belong to. */
export type RepositoryWork = { work?: ProjectWork; links: Record<string, ProjectLinks>; error?: { code: string; host: string; publicKey: string }; at: number };
export type WorkSnapshot = Readonly<Record<string, RepositoryWork>>;
export type WorkHost = { name: string; publicKey: string; connection: Pick<HubConnection, 'projectWorkAvailable' | 'projectWork' | 'projectLinks' | 'subscribe'> };

const REFRESH_MS = 120_000, RETURN_MS = 30_000, CHECKING_MS = 5_000, CHECKING_LOOKS = 4, WORKERS = 3;
// A phone can switch the Host filter without leaving an open project.
// Keep late answers from a previous selection in that selection's store.
function createWorkStore() {
  const listeners = new Set<() => void>();
  let snapshot: WorkSnapshot = {};
  return {
    latest: new Map<string, symbol>(),
    answered: new Map<string, string>(),
    read: () => snapshot,
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    change(repository: string, next: Partial<RepositoryWork>) {
      snapshot = { ...snapshot, [repository]: { ...snapshot[repository] ?? { links: {}, at: 0 }, ...next } };
      for (const listener of [...listeners]) listener();
    },
  };
}
let shared = createWorkStore();
export const readWork = (): WorkSnapshot => shared.read();
/** Tests start each case without anything read. */
export function resetWork(): void { shared = createWorkStore(); }

/** A Host that can ask GitHub but got no answer says more than one that cannot ask. */
const weight = (code: string) => code === 'github_cli_missing' ? 0 : code === 'github_cli_signed_out' ? 1 : 2;
async function refreshRepository(repository: string, hosts: readonly WorkHost[], store: ReturnType<typeof createWorkStore>, current: () => boolean): Promise<void> {
  const { answered, change } = store;
  const key = repository.toLowerCase(), first = answered.get(key);
  let error: RepositoryWork['error'];
  for (const host of [...hosts].sort((a, b) => Number(b.publicKey === first) - Number(a.publicKey === first))) {
    if (!current()) return;
    let work: ProjectWork;
    try { work = await host.connection.projectWork(repository); }
    catch (reason) {
      const code = reason instanceof HubHttpError ? reason.code ?? 'failed' : 'failed';
      if (!error || weight(code) > weight(error.code)) error = { code, host: host.name, publicKey: host.publicKey };
      continue;
    }
    if (!current()) return;
    answered.set(key, host.publicKey);
    change(key, { work, error: undefined, at: Date.now() });
    const numbers = { pulls: work.pulls.map(pull => pull.number), issues: work.issues.map(issue => issue.number) };
    if (numbers.pulls.length || numbers.issues.length) await Promise.all(hosts.map(async ({ connection, publicKey }) => {
      // A Host that does not answer keeps what it said before.
      const links = await connection.projectLinks(repository, numbers).catch(() => undefined);
      if (links && current()) change(key, { links: { ...store.read()[key]!.links, [publicKey]: links } });
    }));
    return;
  }
  if (error && current()) change(key, { error, at: Date.now() });
}
/** Resolves to whether GitHub is still working out if something can be merged. */
export async function refreshWork(repositories: readonly string[], hosts: readonly WorkHost[], store = shared, active = () => true): Promise<boolean> {
  // Claim every repository now. A worker may reach the fourth item only
  // after a newer refresh has already finished it.
  const queue = repositories.map(repository => {
    const key = repository.toLowerCase(), request = Symbol();
    store.latest.set(key, request);
    return () => refreshRepository(repository, hosts, store, () => active() && store.latest.get(key) === request);
  });
  await Promise.all(Array.from({ length: WORKERS }, async () => {
    for (let run = queue.shift(); run; run = queue.shift()) await run();
  }));
  return repositories.some(name => store.read()[name.toLowerCase()]?.work?.pulls.some(pull => pull.state === 'checking'));
}

/** Reads the repositories while a project is on screen, and again when the window comes back. */
export function useProjectWork(repositories: readonly string[], hosts: readonly WorkHost[], scope: "shared" | "selection" = "shared"): { snapshot: WorkSnapshot; offered: boolean; loading: boolean; retry: () => void } {
  const [attempt, setAttempt] = useState(0), [loading, setLoading] = useState(false);
  const available = () => hosts.filter(host => host.connection.projectWorkAvailable);
  const ready = useSyncExternalStore(listener => { const stops = hosts.map(host => host.connection.subscribe(listener)); return () => { for (const stop of stops) stop(); }; },
    () => available().map(host => host.publicKey).join('\n'), () => '');
  const selection = scope === "selection" ? ready : undefined;
  const store = useMemo(() => selection === undefined ? shared : createWorkStore(), [selection]);
  const work = useSyncExternalStore(store.subscribe, store.read, store.read);
  const latest = useRef({ repositories, available }); latest.current = { repositories, available };
  const names = repositories.join('\n').toLowerCase();
  useEffect(() => {
    if (!ready || !names) return;
    let alive = true, busy = false, at = 0, looks = 0, timer: ReturnType<typeof setTimeout> | undefined;
    const read = async () => {
      clearTimeout(timer);
      if (busy) return;
      let checking = false;
      if (document.visibilityState === 'visible') {
        busy = true; setLoading(true);
        checking = await refreshWork(latest.current.repositories, latest.current.available(), store, () => alive);
        busy = false; at = Date.now();
        if (!alive) return;
        setLoading(false);
      }
      looks = checking ? looks + 1 : 0;
      timer = setTimeout(() => { void read(); }, checking && looks <= CHECKING_LOOKS ? CHECKING_MS : REFRESH_MS);
    };
    const back = () => { if (document.visibilityState === 'visible' && Date.now() - at > RETURN_MS) void read(); };
    void read();
    window.addEventListener('focus', back); document.addEventListener('visibilitychange', back);
    return () => { alive = false; setLoading(false); clearTimeout(timer); window.removeEventListener('focus', back); document.removeEventListener('visibilitychange', back); };
  }, [ready, names, attempt, store]);
  return { snapshot: work, offered: !!ready, loading, retry: () => setAttempt(old => old + 1) };
}
