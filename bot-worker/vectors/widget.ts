import { writeFileSync } from "node:fs";
import { generator, judge, markup, written } from "./widget-cases.js";

const random = generator(20261225);
const cases = [...written.map(judge), ...Array.from({ length: 1500 }, () => judge(markup(random)))].filter((entry) => entry.html.trim());
writeFileSync(new URL("./widget.json", import.meta.url), `${JSON.stringify(cases)}\n`);
