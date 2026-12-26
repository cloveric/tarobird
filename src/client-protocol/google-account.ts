import { z } from "zod";

/** Distinct capabilities prevent Docs sign-in from ever falling back to the Calendar endpoint on older Hosts. */
export const GOOGLE_DOCS_LOGIN_CAPABILITY = "google-docs-login.v1";
export const GOOGLE_ACCOUNT_CAPABILITY = "google-account.v1";
export const googleAccountStatusSchema = z.object({
  /** This Host has a client to sign in with: TaroBird's own or one of the owner. */
  configured: z.boolean(),
  /** Google's page is waiting in a browser on the Host's computer. */
  connecting: z.boolean(),
  /** Its client also asks for documents. */
  asksDocs: z.boolean(),
  /** What the stored sign-in may use. Checks this Host only, never Google. */
  docs: z.boolean(),
  calendar: z.boolean(),
  error: z.string().max(100).optional(),
});
export type GoogleAccountStatus = z.infer<typeof googleAccountStatusSchema>;
export const googleAccountConnectSchema = z.object({ url: z.string().max(4096).startsWith("https://accounts.google.com/") });
