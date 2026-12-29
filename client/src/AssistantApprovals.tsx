import { lazy, Suspense } from "react";
import { useAssistantRequest, type ApprovalHost } from "./assistant-requests.js";

const ApprovalDialog = lazy(() => import("./OutsideAssistants.js").then(module => ({ default: module.ApprovalDialog })));
/** Mounted once for the whole App, so the question reaches the owner anywhere.
 * Its dialog loads with the first question. */
export function AssistantApprovals({ hosts }: { hosts: readonly ApprovalHost[] }) {
  const found = useAssistantRequest(hosts);
  return found ? <Suspense fallback={null}><ApprovalDialog key={`${found.host.id}:${found.request.id}`} host={found.host} request={found.request}/></Suspense> : null;
}
