import { z } from "zod";
import { idSchema, textSchema } from "./index.js";

// Local review metadata only. Native files and immutable delivery pins remain
// separate; importing this schema must not pull in a client connection/runtime.
export const shareDraftSchema = z.object({
  text: textSchema,
  recipient: z.union([idSchema, z.literal("")]),
  // The old local recipient field stays empty for another pairing. Older
  // clients cannot interpret a remote conversation ID as a local selection.
  remote: z.object({ hubKey: z.string().min(1).max(512), deviceId: idSchema, conversationId: idSchema }).optional(),
  // A conversation that does not exist yet: it is created only when the share
  // is sent. Older clients drop this field and ask for a destination again.
  newChat: z.object({ hubKey: z.string().min(1).max(512), deviceId: idSchema, botId: idSchema }).optional(),
  mentions: z.array(idSchema).max(64),
});
export type ShareDraft = z.infer<typeof shareDraftSchema>;
export type SavedShareDraft = { revision?: string; draft?: ShareDraft; retired: boolean };
