import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";
import type { Message } from "../../src/client-protocol/index.js";
import type { HubConnection } from "../src/connection.js";
import { ImagePreview } from "../src/ImagePreview.js";
import type { ImageViewerProps } from "../src/ImageViewer.js";
import { RichMessagePreview } from "../src/RichMessagePreview.js";
import { useAttachment } from "../src/use-attachment.js";
import { WorkbenchFileEntryContext } from "../src/workbench-file.js";

const viewer = vi.hoisted(() => vi.fn((_props: ImageViewerProps) => null));
vi.mock("../src/i18n.js", async importOriginal => ({ ...await importOriginal<typeof import("../src/i18n.js")>(), useLocale: () => "zh" }));
vi.mock("../src/ImageViewer.js", () => ({ ImageViewer: viewer }));
vi.mock("../src/use-attachment.js", () => ({ useAttachment: vi.fn() }));
const connection = {} as HubConnection;
const original = { id: "first", blob: new Blob(["first"]), url: "blob:first", retry: vi.fn() };
const second = { id: "second", blob: new Blob(["second"]), url: "blob:second", retry: vi.fn() };

afterEach(() => { vi.unstubAllGlobals(); vi.clearAllMocks(); });

it("keeps native image dragging available on a desktop quote with workbench support", () => {
  vi.stubGlobal("window", { tarobotDesktop: { engine: "electron" } });
  vi.mocked(useAttachment).mockReturnValue(original);
  const message = { blocks: [{ type: "image", attachmentId: original.id }] } as Message;
  const markup = renderToStaticMarkup(<WorkbenchFileEntryContext.Provider value={{ open: vi.fn(), startDrag: vi.fn(), endDrag: vi.fn() }}>
    <RichMessagePreview message={message} connection={connection}/>
  </WorkbenchFileEntryContext.Provider>);
  expect(markup).toMatch(/<img [^>]*src="blob:first"/);
  expect(markup).not.toContain('draggable="false"');
});

it("saves only the selected authenticated original, including after navigating back", () => {
  const save = vi.fn();
  const images = [{ id: original.id }, { id: second.id }];
  const current = (selected: string) => {
    renderToStaticMarkup(<ImagePreview saveLabel="保存原图" connection={connection} original={original} images={images}
      selected={selected} select={vi.fn()} close={vi.fn()} saving={false} save={save}/>);
    return viewer.mock.lastCall![0];
  };
  vi.mocked(useAttachment).mockReturnValue({ url: undefined, retry: vi.fn() });
  current(second.id).save("save");
  expect(save).not.toHaveBeenCalled();
  vi.mocked(useAttachment).mockReturnValue(second);
  const next = current(second.id);
  expect(next.saveLabel).toBe("保存原图");
  next.save("save");
  expect(save.mock.lastCall![1]).toBe(images[1]);
  expect(save.mock.lastCall![2]).toBe(second.blob);
  current(original.id).save("save");
  expect(save.mock.lastCall![1]).toBe(images[0]);
  expect(save.mock.lastCall![2]).toBe(original.blob);
});
