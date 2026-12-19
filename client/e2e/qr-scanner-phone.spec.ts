import { test, expect, type Page } from "@playwright/test";
import QRCode from "qrcode";
import { createServer } from "./fixtures/vite.js";
import { pairingLink, type PairingPayload } from "../src/pairing-link.js";

// A canvas stands in for the camera: this covers the page, not a physical lens.
let server: Awaited<ReturnType<typeof createServer>>, base: string;
test.use({ hasTouch: true, viewport: { width: 390, height: 844 } });
test.beforeAll(async () => { server = await createServer({ server: { port: 0, host: "127.0.0.1" } }); await server.listen(); base = server.resolvedUrls!.local[0] + "e2e/fixtures/qr-scanner.html"; });
test.afterAll(async () => { await server?.close(); });

const payload: PairingPayload = { v: 1, kind: "connect", hubPublicKey: "A".repeat(48), routes: [{ name: "Direct", url: "https://192.168.10.20:8788" }], invite: "a".repeat(43) };
type Probe = { requests: number; streams: MediaStream[]; canvas: HTMLCanvasElement; mode: "grant" | "deny" | "hold"; release?: () => void };
const probe = <T,>(page: Page, read: (value: Probe) => T) => page.evaluate(`(${read.toString()})(window.cameraProbe)`) as Promise<T>;

async function open(page: Page, os: "ios" | "android", mode: Probe["mode"] = "grant") {
  await page.goto(`${base}?os=${os}`);
  await page.evaluate(mode => {
    const canvas = document.createElement("canvas"); canvas.width = 720; canvas.height = 1280;
    const context = canvas.getContext("2d")!; context.fillRect(0, 0, 720, 1280);
    // A lens delivers frames all the time; a canvas only when it is painted.
    setInterval(() => context.drawImage(canvas, 0, 0), 60);
    const state: Probe = { requests: 0, streams: [], canvas, mode };
    Object.assign(window, { cameraProbe: state });
    Object.getPrototypeOf(navigator.mediaDevices).getUserMedia = async () => {
      state.requests++;
      if (state.mode === "deny") throw new DOMException("denied", "NotAllowedError");
      if (state.mode === "hold") await new Promise<void>(resolve => { state.release = resolve; });
      const stream = canvas.captureStream(10); state.streams.push(stream); return stream;
    };
  }, mode);
  await page.getByRole("button", { name: "Open scanner" }).tap();
}
async function show(page: Page, dark = "#000000", light = "#ffffff") {
  const url = await QRCode.toDataURL(pairingLink(payload), { width: 600, margin: 4, color: { dark, light } });
  await page.evaluate(async ({ url, light }) => {
    const { canvas } = (window as unknown as { cameraProbe: Probe }).cameraProbe, context = canvas.getContext("2d")!;
    const image = new Image(); image.src = url; await image.decode();
    context.fillStyle = light; context.fillRect(0, 0, 720, 1280); context.drawImage(image, 60, 340, 600, 600);
  }, { url, light });
}
const comeBack = (page: Page) => page.evaluate(() => {
  for (const state of ["hidden", "visible"]) { Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state }); document.dispatchEvent(new Event("visibilitychange")); }
});
const stopped = (page: Page) => probe(page, value => value.streams.every(stream => stream.getTracks().every(track => track.readyState === "ended")));
const dialog = (page: Page) => page.getByRole("dialog");

for (const os of ["ios", "android"] as const) test(`one tap opens a full-screen camera and one code ends it on ${os}`, async ({ page }) => {
  await open(page, os);
  await expect(page.locator("video")).toBeVisible();
  await expect(page.getByRole("heading", { name: "扫描连接二维码", exact: true })).toBeVisible();
  await expect(dialog(page).getByRole("status")).toContainText("对准电脑或已连手机上的二维码");
  expect(await probe(page, value => value.requests)).toBe(1);
  // Dialogs end below the status bar; this page goes behind it.
  await page.evaluate(() => { document.documentElement.style.setProperty("--app-safe-top", "59px"); document.documentElement.style.setProperty("--app-safe-bottom", "34px"); });
  expect((await page.getByRole("button", { name: "关闭", exact: true }).boundingBox())!.y).toBeGreaterThanOrEqual(59);
  expect(await dialog(page).boundingBox()).toEqual({ x: 0, y: 0, width: 390, height: 844 });
  await expect(dialog(page)).toHaveCSS("background-color", "rgb(16, 17, 19)");
  for (const name of ["关闭", "从相册选图", "粘贴连接信息"]) expect((await page.getByRole("button", { name, exact: true }).boundingBox())!.height).toBeGreaterThanOrEqual(44);
  await expect(page.getByRole("button", { name: "打开摄像头", exact: true })).toHaveCount(0);
  await show(page);
  await expect(dialog(page)).toHaveCount(0);
  await expect(page.locator("output")).toHaveText(JSON.stringify(payload));
  await expect(page.locator("output")).toHaveAttribute("data-count", "1");
  expect(await stopped(page)).toBe(true);
  await expect(page.getByRole("button", { name: "Open scanner" })).toBeFocused();
});

test("a short landscape screen keeps the frame, the guide and both ways out visible", async ({ page }) => {
  await page.setViewportSize({ width: 852, height: 393 });
  await open(page, "ios");
  await expect(page.locator(".scanner-reticle")).toBeInViewport({ ratio: 1 });
  await expect(page.locator(".scanner-guide")).toBeInViewport({ ratio: 1 });
  for (const name of ["关闭", "从相册选图", "粘贴连接信息"]) await expect(page.getByRole("button", { name, exact: true })).toBeInViewport({ ratio: 1 });
});

test("closing before the camera answers leaves no camera running", async ({ page }) => {
  await open(page, "ios", "hold");
  await expect(dialog(page).getByRole("status")).toContainText("正在打开摄像头");
  await page.getByRole("button", { name: "关闭", exact: true }).click();
  await expect(dialog(page)).toHaveCount(0);
  await probe(page, value => value.release!());
  await expect.poll(() => probe(page, value => value.streams.length)).toBe(1);
  await expect.poll(() => stopped(page)).toBe(true);
});

test("a refusal on iOS points to the system settings and is checked once after coming back", async ({ page }) => {
  await open(page, "ios", "deny");
  await expect(page.getByRole("alert")).toContainText("摄像头权限未开启");
  await expect(page.getByRole("button", { name: "前往系统设置", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "打开摄像头", exact: true })).toHaveCount(0);
  await comeBack(page);
  await expect.poll(() => probe(page, value => value.requests)).toBe(2);
  await expect(page.getByRole("button", { name: "前往系统设置", exact: true })).toBeVisible();
  // Still refused: nothing asks again by itself.
  await comeBack(page); await comeBack(page); await page.waitForTimeout(300);
  expect(await probe(page, value => value.requests)).toBe(2);
});

test("a first refusal on Android can be asked again, and a granted camera opens on return", async ({ page }) => {
  await open(page, "android", "deny");
  await page.getByRole("button", { name: "打开摄像头", exact: true }).click();
  await expect.poll(() => probe(page, value => value.requests)).toBe(2);
  await expect(page.getByRole("button", { name: "前往系统设置", exact: true })).toBeVisible();
  await probe(page, value => { value.mode = "grant"; });
  await comeBack(page);
  await expect(page.locator("video")).toBeVisible();
  expect(await probe(page, value => value.requests)).toBe(3);
});

test("pasting and pictures use the light page, and the way back opens the camera again", async ({ page }) => {
  await open(page, "ios");
  await expect(page.locator("video")).toBeVisible();
  await page.getByRole("button", { name: "粘贴连接信息", exact: true }).click();
  await expect(page.getByLabel("配对信息", { exact: true })).toBeVisible();
  await expect(dialog(page)).not.toHaveClass(/is-immersive/);
  expect(await stopped(page)).toBe(true);
  await page.getByRole("button", { name: "返回扫码", exact: true }).click();
  await expect(page.locator("video")).toBeVisible();
  expect(await probe(page, value => value.requests)).toBe(2);
  await page.getByLabel("二维码图片", { exact: true }).setInputFiles({ name: "bad.png", mimeType: "image/png", buffer: await QRCode.toBuffer("https://invalid.test/") });
  await expect(page.getByRole("heading", { name: "导入二维码图片", exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("这不是 TaroBird 配对码");
  await expect(dialog(page)).not.toHaveClass(/is-immersive/);
  expect(await stopped(page)).toBe(true);
});

test("a light-on-dark code is read once the slow hint appears", async ({ page }) => {
  // iOS WebViews have no platform reader, so the bundled one has to manage.
  await page.addInitScript(() => { Reflect.deleteProperty(window, "BarcodeDetector"); });
  await open(page, "ios");
  await expect(page.locator("video")).toBeVisible();
  await show(page, "#f4f4f4", "#141414");
  await page.waitForTimeout(1_500);
  await expect(dialog(page)).toBeVisible();
  await expect(page.locator("output")).toHaveText(JSON.stringify(payload), { timeout: 10_000 });
  await expect(dialog(page)).toHaveCount(0);
});

test("the iOS local network hint belongs to a LAN address and goes away after the first attempt", async ({ page }) => {
  const design = new URL("pairing-design.html?view=phone&os=ios", base).href, hint = page.getByText(/如果 iOS 询问本地网络权限/);
  const review = async (url: string) => {
    await page.goto(design);
    await page.getByRole("button", { name: "粘贴连接信息", exact: true }).click();
    await page.getByLabel("配对信息", { exact: true }).fill(pairingLink({ ...payload, hubPublicKey: `MCowBQYDK2VwAyEA${"A".repeat(43)}=`, routes: [{ name: "Direct", url }] }));
    await page.getByRole("button", { name: "使用配对信息", exact: true }).click();
    await expect(page.getByText("已读取主机信息", { exact: true })).toBeVisible();
  };
  await review("https://hub.example.com"); await expect(hint).toHaveCount(0);
  await review("https://192.168.10.20:8788"); await expect(hint).toBeVisible();
  // Reading it once is not an attempt.
  await review("https://192.168.10.20:8788"); await expect(hint).toBeVisible();
  await page.getByRole("button", { name: /下一步/ }).click();
  await expect.poll(() => page.evaluate(() => localStorage.getItem("tarobot.local-network-hint"))).toBe("1");
  await review("https://192.168.10.20:8788"); await expect(hint).toHaveCount(0);
});
