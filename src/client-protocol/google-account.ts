import { z } from "zod";

/** The App can import the owner's Google sign-in client and start or end one sign-in for Docs and Calendar. */
export const GOOGLE_ACCOUNT_CAPABILITY = "google-account.v1";
export const googleAccountStatusSchema = z.object({
  /** A Google sign-in client was imported on this Host. */
  configured: z.boolean(),
  /** Google's page is waiting in a browser on the Host's computer. */
  connecting: z.boolean(),
  /** What the stored sign-in may use. Checks this Host only, never Google. */
  docs: z.boolean(),
  calendar: z.boolean(),
  error: z.string().max(100).optional(),
});
export type GoogleAccountStatus = z.infer<typeof googleAccountStatusSchema>;
export const googleAccountConnectSchema = z.object({ url: z.string().max(4096).startsWith("https://accounts.google.com/") });
/** Google's file for a sign-in client is about 500 bytes. */
export const GOOGLE_CLIENT_FILE_BYTES = 16 * 1024;
