import { expect, it, vi } from "vitest";
import { insertImageReferences, offsetImageReferences, referencedImages, restoreImageDraft, withoutImageReference } from "../src/composer-image-drop.js";

const image = () => new File(["image"], "shot.png", { type: "image/png" });
const textFile = new File(["text"], "a.txt", { type: "text/plain" });

it("offsets valid references separately for each restored message, with same names and mixed file types", () => {
  const previous = image(), one = image(), two = image(), three = image();
  const incoming = restoreImageDraft([textFile, previous], [
    { text: "第一条【图片 #1 shot.png】", files: [one] },
    { text: "第二条【Image #1 shot.png】【画像 #2 shot.png】", files: [textFile, two, three] },
  ]);
  expect(incoming.paragraphs).toEqual(["第一条【图片 #2 shot.png】", "第二条【Image #3 shot.png】【画像 #4 shot.png】"]);
  expect(incoming.files).toEqual([one, textFile, two, three]);
  const files = [textFile, previous, ...incoming.files];
  expect([...referencedImages(incoming.paragraphs.join(" "), files)]).toEqual([[2, 2], [4, 3], [5, 4]]);
  expect(withoutImageReference(incoming.paragraphs.join(" "), files, 2)).toEqual("第一条 第二条【Image #2 shot.png】【画像 #3 shot.png】");
});

it("leaves unrelated text alone when moving to a side draft or removing a file", () => {
  const seed = "【图片 #1 demo.png】【图片 #2 shot.png】";
  expect(offsetImageReferences(seed, [image()], 1)).toBe(seed);
  expect(withoutImageReference(seed, [image()], 0)).toBe(seed);
  expect(offsetImageReferences("【图片 #1 shot.png】", [image()], 1)).toBe("【图片 #2 shot.png】");
});

it("never restores already sent text after the controlled input handled the insertion", () => {
  const field = Object.assign(new EventTarget(), { value: "sent", focus() {}, setSelectionRange() {} });
  const change = vi.fn();
  vi.stubGlobal("document", { activeElement: field, execCommand(_cmd: string, _ui: boolean, marks: string) {
    field.value = marks;
    field.dispatchEvent(new Event("input"));
    return true;
  } });
  try {
    insertImageReferences({ field: { current: field as unknown as HTMLTextAreaElement }, text: "sent", files: [], change },
      { index: 4, x: 0, y: 0, height: 20 }, [image()]);
    expect(change).not.toHaveBeenCalled();
    expect(field.value).not.toContain("sent");
  } finally { vi.unstubAllGlobals(); }
});
