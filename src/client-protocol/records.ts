/** Records every Host and device keeps a copy of. A removal stays as a marker, so it
 * still reaches a Host or device that was away. */
export type VersionedRecord = { id: string; updatedAt: number };

/** Removal is final for an ID, even if a disconnected device edits it later. Live edits use
 * time, then content, so the result does not depend on who compares them. */
export function supersedesRecord<R extends VersionedRecord>(known: R | undefined, next: R, content: (record: R) => string): boolean {
  if (!known) return true;
  const gone = "removed" in next;
  if ("removed" in known !== gone) return gone;
  if (known.updatedAt !== next.updatedAt) return known.updatedAt < next.updatedAt;
  return content(known) < content(next);
}

/** The newest version of each record, whatever order the versions arrive in. */
export function mergeRecords<R extends VersionedRecord>(current: readonly R[], incoming: readonly R[], content: (record: R) => string): { records: R[]; changed: boolean } {
  const byId = new Map(current.map(record => [record.id, record]));
  let changed = false;
  for (const record of incoming) {
    if (!supersedesRecord(byId.get(record.id), record, content)) continue;
    byId.set(record.id, record);
    changed = true;
  }
  return { records: [...byId.values()], changed };
}
