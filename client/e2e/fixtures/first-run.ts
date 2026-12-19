import type { Page } from "@playwright/test";

/** A fresh local host first names the CLIs it found; the first-Bot card follows. */
export const passCliCheck = (page: Page) => page.getByRole("button", { name: "下一步：创建 Bot", exact: true }).click();
