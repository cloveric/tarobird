import { z } from "zod";

/** The App can start and end one Google sign-in of the owner for Docs and Calendar. */
export const GOOGLE_ACCOUNT_CAPABILITY = "google-account.v1";
export const googleAccountStatusSchema = z.object({
  /** This Host has a client to sign in with: TaroBird's own or one of the owner. */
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
