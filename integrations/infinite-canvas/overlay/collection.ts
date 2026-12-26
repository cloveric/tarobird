import { hostBridge } from "./host-bridge";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

// The same wire format for ordinary writes and atomic imports. Composite
// Blobs avoid materializing all archive media in JavaScript at once.
function storedBlob(value: unknown): Blob {
    return value instanceof Blob
        ? new Blob([JSON.stringify({ type: value.type, blob: true }) + "\n", value])
        : new Blob([JSON.stringify({ value })]);
}

export async function encodeStoredValue(value: unknown): Promise<Uint8Array> {
    if (value instanceof Blob) return new Uint8Array(await storedBlob(value).arrayBuffer());
    return encoder.encode(JSON.stringify({ value }));
}

export function decodeStoredValue(bytes: Uint8Array): unknown {
    if (bytes[0] !== 123) throw Error("STORAGE_INVALID");
    const line = bytes.indexOf(10);
    if (line === -1) return JSON.parse(decoder.decode(bytes)).value;
    const header = JSON.parse(decoder.decode(bytes.subarray(0, line)));
    if (header.blob !== true || typeof header.type !== "string") throw Error("STORAGE_INVALID");
    return new Blob([bytes.slice(line + 1)], { type: header.type });
}

type HostData = Pick<typeof hostBridge, "dataGet" | "dataPut" | "dataRemove" | "dataKeys">;

export function makeCollection(name: string, host: HostData = hostBridge) {
    const prefix = `${name}/`;
    const keyOf = (key: string) => `${prefix}${key}`;
    const keys = async () => (await host.dataKeys()).filter(key => key.startsWith(prefix));
    return {
        entry(key: string, value: unknown) { return { key: keyOf(key), value: storedBlob(value) }; },
        async getItem<T>(key: string) {
            const bytes = await host.dataGet(keyOf(key));
            return (bytes ? decodeStoredValue(bytes) : null) as T | null;
        },
        async setItem<T>(key: string, value: T) {
            await host.dataPut(keyOf(key), await encodeStoredValue(value));
            return value;
        },
        async removeItem(key: string) { await host.dataRemove(keyOf(key)); },
        async clear() {
            for (const key of await keys()) await host.dataRemove(key);
        },
        async iterate<T, R>(visit: (value: T, key: string, index: number) => R) {
            let index = 0;
            for (const key of await keys()) {
                const bytes = await host.dataGet(key);
                if (!bytes) continue;
                const result = visit(decodeStoredValue(bytes) as T, key.slice(prefix.length), ++index);
                if (result !== undefined) return result;
            }
        },
    };
}
