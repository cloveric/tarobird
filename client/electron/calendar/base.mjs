import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { calendarTimeSchema } from '../../../src/client-protocol/calendar.ts';
import { IcsCalendar } from '../../../src/ics/calendar.ts';

export class CalendarError extends Error {}
export function fail(code = 'invalid') { throw new CalendarError(code); }
export const hash = (...parts) => createHash('sha256').update(JSON.stringify(parts)).digest('hex');
export const small = value => typeof value === 'string' ? value.slice(0, 256) : '';
export const zone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
export function fileCalendar(text) {
  const parsed = IcsCalendar.read(text, zone());
  if (!parsed || !parsed.hasEvents) fail('file');
  return parsed;
}
export function dates(start, end, allDay) {
  if (!start || !end) fail();
  const time = allDay
    ? { allDay: true, from: start.slice(0, 10), to: new Date(Date.parse(end.slice(0, 10)) - 86400000).toISOString().slice(0, 10) }
    : { allDay: false, from: Date.parse(start), to: Date.parse(end) };
  return calendarTimeSchema.parse(time);
}
export async function nativeCommand(binary, job, signal) {
  signal.throwIfAborted();
  const answer = await new Promise((resolve, reject) => {
    const child = execFile(binary, [], { signal, timeout: job.action === 'connect' ? 120000 : 12000,
      env: { PATH: '/usr/bin:/bin' }, maxBuffer: 12000000 }, (error, output) => {
      if (error) { reject(new CalendarError(job.xml ? 'invalid' : 'unavailable')); return; }
      try { resolve(JSON.parse(output)); } catch { reject(new CalendarError('invalid')); }
    });
    child.stdin.on('error', () => {});
    child.stdin.end(JSON.stringify(job));
  });
  if (answer.error) fail(answer.error);
  return answer;
}
export async function readText(response, max = 2000000) {
  const chunks = [];
  let size = 0;
  if (!response.body) fail();
  for await (const chunk of response.body) {
    if ((size += chunk.length) > max) fail('limit');
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString('utf8');
}
export function checkedCalendars(values) {
  const list = new Map();
  for (const { id, name } of values) {
    if (typeof id !== 'string' || !id || id.length > 4096 || id === '.' || id === '..') fail();
    list.set(id, { id, name: small(name) || small(id) });
    if (list.size > 200) fail('limit');
  }
  if (!list.size) fail('empty');
  return [...list.values()];
}
