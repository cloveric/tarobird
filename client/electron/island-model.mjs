// What the island shows for a set of rows. Pure functions: the page draws the
// answer, tests check it without a screen.
export const FRESH_MS = 10_000;
export const SETTLED_MS = 20_000;
export const LIST_HEIGHT = 380;
const RANK = { approval: 0, question: 0, failed: 1, done: 2, working: 3 };

export const rowKey = row => `${row.hostId}:${row.conversationId}`;
export const needsYou = row => row.state === 'approval' || row.state === 'question';
export const isFinished = row => row.state === 'done' || row.state === 'failed';
/** One request or one finished reply. A new one never inherits an old decision. */
export const rowSignature = row => `${row.state}:${row.requestId ?? row.since}`;

/** Requests first (longest waiting on top), then finished (newest on top), then work in progress. */
export function orderRows(rows) {
  return [...rows].sort((a, b) => RANK[a.state] - RANK[b.state]
    || (isFinished(a) ? b.since - a.since : a.since - b.since) || rowKey(a).localeCompare(rowKey(b)));
}

/** Between a press here and the Host's next update the row already shows the
 * decision; the first change from the Host replaces it. When none comes, the
 * request returns instead of staying hidden. */
export function applySettled(rows, settled, now) {
  const out = [];
  for (const row of rows) {
    const key = rowKey(row), decision = settled.get(key);
    if (!decision) { out.push(row); continue; }
    if (decision.signature !== rowSignature(row) || now - decision.since > SETTLED_MS) { settled.delete(key); out.push(row); continue; }
    if (decision.as === 'working') out.push({ ...row, state: 'working', text: decision.text ?? '', detail: undefined, requestId: undefined, allow: undefined, deny: undefined, reply: undefined, since: decision.since });
  }
  for (const key of settled.keys()) if (!rows.some(row => rowKey(row) === key)) settled.delete(key);
  return out;
}

/** At rest: whoever needs you stands out until answered; a finished reply does
 * for a moment, then everything folds back into the small tab. */
export function restView(rows, freshUntil, now) {
  const ordered = orderRows(rows);
  const ask = ordered.find(needsYou); if (ask) return { view: 'peek', key: rowKey(ask) };
  const fresh = ordered.find(row => isFinished(row) && (freshUntil.get(rowKey(row)) ?? 0) > now);
  if (fresh) return { view: 'peek', key: rowKey(fresh) };
  return { view: rows.length ? 'pill' : 'none' };
}

export const cardFor = row => needsYou(row) ? 'ask' : 'reply';
/** Opening the one standing out shows its card; opening the tab shows everybody. */
export function openView(rows, current) {
  const row = current.view === 'peek' && rows.find(item => rowKey(item) === current.key);
  return row && row.state !== 'working' ? { view: cardFor(row), key: current.key } : { view: rows.length ? 'list' : 'none' };
}

export function pillSummary(rows) {
  const working = rows.filter(row => !isFinished(row)).length, failed = rows.filter(row => row.state === 'failed').length;
  if (working) return { label: 'working', count: working };
  return failed === rows.length ? { label: 'failed', count: failed } : { label: 'done', count: rows.length };
}

/** Rows grouped by host in order of their most urgent row, cut so that the
 * card always fits its window. Whatever is cut is counted, never dropped silently. */
export function listLayout(rows, quotaCount, more = 0) {
  const ordered = orderRows(rows);
  let shown = ordered.length, groups;
  for (;; shown--) {
    groups = new Map();
    for (const row of ordered.slice(0, shown)) { const group = groups.get(row.hostId) ?? { name: row.hostName, rows: [] }; group.rows.push(row); groups.set(row.hostId, group); }
    const rest = ordered.length - shown + more;
    if (shown <= 1 || shown * 36 + [...groups.values()].filter(group => group.name).length * 26 + quotaCount * 36 + (rest ? 22 : 0) + 34 <= LIST_HEIGHT) return { groups: [...groups.values()], more: rest };
  }
}

export const fill = (template, ...values) => String(template ?? '').replace(/\{(\d)\}/g, (_match, index) => String(values[index] ?? ''));
/** Use the selected window's deadline, never its full period or depletion estimate. */
export function quotaCountdown(resetsAt, now, labels) {
  const ms = resetsAt - now;
  if (!Number.isFinite(ms) || ms <= 0) return '';
  const hours = Math.floor(ms / 3_600_000);
  if (hours >= 24) {
    const days = Math.floor(hours / 24);
    return days === 1 ? labels.resetDay : fill(labels.resetDays, days);
  }
  if (hours) return fill(labels.resetHours, hours);
  return fill(labels.resetMinutes, Math.ceil(ms / 60_000));
}
export function elapsed(since, now, labels) {
  const minutes = Math.floor((now - since) / 60_000);
  if (minutes < 1) return labels.justNow ?? '';
  return minutes < 60 ? fill(labels.minutes, minutes) : fill(labels.hours, Math.floor(minutes / 60), minutes % 60);
}
