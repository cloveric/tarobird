import { createRoot } from "react-dom/client";
import "../../src/styles.css";
import "../../src/projects.css";
import type { HubConnection } from "../../src/connection.js";
import { ProjectFiles } from "../../src/ProjectFiles.js";
import type { ProjectHost, ProjectView } from "../../src/project-model.js";

const query = new URLSearchParams(location.search);
const fixture = { opened: [] as string[], folders: query.get("folders") ?? "" };
Object.assign(window, { projectFiles: fixture });
const entry = { name: "README.md", path: "README.md", kind: "file", size: 7, mtimeMs: 1, sensitive: false, heavy: false };

const hosts = (query.get("hosts") ?? "here").split(",").map(name => {
  const connection = {
    identity: { hubPublicKey: name }, sessionEpoch: 1, projectsAvailable: true, projectFoldersAvailable: name !== "old",
    state: { status: "online", user: { role: "owner" }, bots: [], workspaceFilesAvailable: true, workspaceFilesDownloadAvailable: true },
    subscribe: () => () => {}, getSnapshot: () => connection.state,
    async projectFolders() {
      if (fixture.folders === "fails") throw new Error("unavailable");
      return { folders: fixture.folders === "none" ? [] : [{ path: "~/demo", name: "demo", conversations: [{ id: "chat", botId: "bot" }] }], canOpen: query.get("open") !== "never" };
    },
    async openWorkspaceFolder(conversation: string, bot: string) {
      if (query.get("open") === "fails") throw new Error("workspace_folder_open_failed");
      fixture.opened.push([name, conversation, bot].join(" "));
    },
    async http(url: string) {
      if (url.includes("/workspace-files/tree")) return { workspaceName: "demo", path: "", entries: [entry], truncated: false, changedFiles: [], fingerprint: "1" };
      if (url.includes("/workspace-files/preview")) return { kind: "text", path: entry.path, name: entry.name, size: 7, mtimeMs: 1, language: "markdown", markdown: true, sensitive: false, lines: 1, truncated: false, content: "# Demo\n" };
      throw new Error(url);
    },
  };
  return { id: name, name, publicKey: name, connection: connection as unknown as HubConnection, bots: [{ id: "bot", name: "Bot", managed: true, online: true }],
    conversations: [{ id: "chat", title: "Chat", type: "direct", botIds: ["bot"], archived: false }] } as unknown as ProjectHost;
});
const project = { id: "demo", name: "demo", repositories: ["octo/demo"], entries: [], asking: 0, working: 0, at: 0 } as unknown as ProjectView;

createRoot(document.getElementById("root")!).render(<main className="project-page" style={{ height: "100dvh" }}>
  <ProjectFiles project={project} hosts={hosts} localHostKey="here" open={() => {}} start={() => {}}/>
</main>);
