import { MAX_FRAME_BYTES } from '../../src/client-protocol/index.js';
import type { VersionedRecord } from '../../src/client-protocol/records.js';

const RETRY_MS = 15_000;

/** What this device keeps. */
export interface RecordStore<R extends VersionedRecord> {
  records(): readonly R[];
  accept(records: readonly R[]): void;
  subscribe(listener: () => void): () => void;
  supersedes(known: R | undefined, next: R): boolean;
  /** `field` is the name of the list in the body of a change. */
  field: string;
  batch: number;
}
/** One Host that keeps the same records. */
export interface RecordHost<R extends VersionedRecord> {
  available(): boolean;
  /** Changes with every new sign-in on this connection. */
  session(): number;
  read(): Promise<readonly R[]>;
  save(records: readonly R[]): Promise<readonly R[]>;
  /** Availability may have changed. */
  subscribe(listener: () => void): () => void;
  /** The Host has newer records; without them, read again. */
  changed(listener: (records: readonly R[] | undefined) => void): () => void;
}
type Link<R extends VersionedRecord> = { host: RecordHost<R>; known?: readonly R[]; session?: number; refresh?: boolean; busy?: Promise<void>; again?: boolean; off: (() => void)[] };

/** Keeps this device and every reachable Host on the newest version of each record. */
export class RecordSync<R extends VersionedRecord> {
  private readonly links: Link<R>[];
  private readonly off: () => void;
  private retry?: ReturnType<typeof setTimeout>;
  private closed = false;

  constructor(private readonly store: RecordStore<R>, hosts: readonly RecordHost<R>[]) {
    this.links = hosts.map(host => ({ host, off: [] }));
    for (const link of this.links) link.off.push(
      link.host.subscribe(() => { if (link.host.available() && link.session !== link.host.session()) this.update(link); }),
      link.host.changed(records => {
        if (!records) { link.refresh = true; this.update(link); return; }
        link.known = records;
        store.accept(records);
      }),
    );
    this.off = store.subscribe(() => { for (const link of this.links) if (link.known && this.missing(link).length) this.update(link); });
    for (const link of this.links) this.update(link);
  }

  private missing(link: Link<R>): R[] {
    const known = new Map((link.known ?? []).map(record => [record.id, record]));
    return this.store.records().filter(record => this.store.supersedes(known.get(record.id), record));
  }

  /** The initial catch-up may be much larger than an ordinary edit. Measure
   * the actual UTF-8 PATCH body and only send whole records. */
  private firstBatch(missing: readonly R[]): R[] {
    const encoder = new TextEncoder();
    let bytes = `{"${this.store.field}":[]}`.length;
    const batch: R[] = [];
    // An over-capacity addition would reject the entire PATCH, including removals.
    const removals = missing.filter(record => 'removed' in record);
    for (const record of removals.length ? removals : missing) {
      if (batch.length === this.store.batch) break;
      bytes += encoder.encode(JSON.stringify(record)).length + (batch.length ? 1 : 0);
      if (bytes > MAX_FRAME_BYTES) break;
      batch.push(record);
    }
    return batch;
  }

  private update(link: Link<R>): void {
    if (this.closed || !link.host.available()) return;
    if (link.busy) { link.again = true; return; }
    link.busy = this.run(link).catch(() => {
      // Kept on this device; try again while the list is in use.
      if (!this.closed) this.retry ??= setTimeout(() => { this.retry = undefined; for (const item of this.links) this.update(item); }, RETRY_MS);
    }).finally(() => {
      link.busy = undefined;
      if (link.again) { link.again = false; this.update(link); }
    });
  }

  private async run(link: Link<R>): Promise<void> {
    const { host } = link, session = host.session();
    const current = () => !this.closed && host.available() && host.session() === session;
    if (link.refresh || !link.known || link.session !== session) {
      link.refresh = false;
      const records = await host.read().catch(error => { link.refresh = true; throw error; });
      if (!current()) return;
      link.known = records;
      link.session = session;
      this.store.accept(link.known);
    }
    const missing = this.missing(link);
    if (!missing.length) return;
    const batch = this.firstBatch(missing);
    if (!batch.length) throw new Error('record_too_large');
    const saved = await host.save(batch);
    if (!current()) return;
    link.known = saved;
    this.store.accept(link.known);
    // Recompute what is missing after each acknowledgement, including any newer edits.
    if (batch.length < missing.length) link.again = true;
  }

  /** Read every Host again, for example because the person asked for it. */
  refresh(): void { for (const link of this.links) { link.refresh = true; this.update(link); } }

  close(): void {
    this.closed = true;
    this.off();
    clearTimeout(this.retry);
    for (const link of this.links) for (const off of link.off) off();
  }
}
