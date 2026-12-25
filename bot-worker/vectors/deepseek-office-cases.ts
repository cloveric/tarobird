// Composed DeepSeek configurations for vectors/deepseek.ts. Synthetic data only.
import { Document, Scalar, stringify } from "yaml";

const row = (config: string) => `- id: office-kit\n  name: '@deepseek-ai/dsh-office-kit'\n${config}`;
const withConfig = (body: string) => row(`  config:\n${body.split("\n").map(line => line && `    ${line}`).join("\n")}\n`);

// Text that a layout could get wrong.
const texts = ["", " ", "plain", "two words", "a: b", "a:b", "a #b", "a#b", "- x", "-x", "-", "?", "? x", "?x", ":", ":x", "x:", "true", "True", "false", "null", "~", "Null", "0", "12", "-3", "+4", "1.50", "1e3", "1E-7", "0x1F", "0o17", ".5", "5.", ".inf",
  "-.INF", ".nan", "012", "1_000", "2025-12-25", "yes", "no", "=", "<<", "it's", "say \"hi\"", "both ' and \"", "'", "\"", "[x]", "{x}", "a, b", "a [b]", "&a", "*a", "!a", "|", ">", "%x", "@x", "`x`", "#x", "tab\tinside", "\tlead", "trail\t", " lead", "trail ",
  "line\nbreak", "line\n", "line\n\n", "\nlead", "\n", "\n\n", "a\n b", "a\n\nb", "a\n\n\nb\n", " a\nb", "a \nb", "a\n\tb", "a\nb: c", "a\n- b", "a\n#b", "---", "--- x", "a\n---", "a\n--- b", "...", "bell\u0007", "nul\u0000", "esc\u001b[0m", "del\u007f", "nel\u0085", "nbsp\u00a0x",
  "ls\u2028x", "\ufeffbom", "emoji 😀 text", "中文 文本", "C:\\path\\new", "back\\slash", "/fonts/custom", "$HOME/x", "${x}", "https://example.invalid/a?b=c#d", "a".repeat(120), "word ".repeat(40).trim(), `${"word ".repeat(30)}\nsecond ${"line ".repeat(20)}`,
  "dshHomePath('office-kit', \"x\")", "process.env.X ?? 'y'", "a\r\nb", "a\rb", "é", "x\n \ny", "x\n  ", "  x\n  y\n", "ends with colon:\n", "long quoted: " + "x".repeat(60) + "\nnext", "tab\tand\nline: " + "y".repeat(40)];

const values = ["17000", "+5", "-0", "0", "00012", "1.50", "1.0", "10.", ".5", "-.5", "1e3", "1.5e3", "1E+21", "1e-7", "1e400", "123456789012345678901234", "0x1f", "0XFF", "0o17", "0b1", "0x", "0o8", ".inf", "-.Inf", "+.inf", ".NaN", "true", "True", "FALSE", "tRue", "null", "Null", "~", "", "2025-12-25", "1:30",
  "plain text", "plain # comment", "a:b", "url: x", "[1, 'two', \"three\"]", "[a, b, ]", "[ ]", "{ }", "{a: 1, b: [x, {c: d}]}", "{a, b: }", "{a: 1,, b: 2}", "[a b, c d]", "['x, y', z]", "[[1], [2]]", "[a\n  , b]", "{\"a\":1}", "{\"a\": 1, 'b': 2}", "[a: b]", "[? a: b]", "[!!js x, y]", "[http://x/y]",
  "'single ''quoted'''", "'two\n  lines'", "'two\n\n  lines'", "\"esc \\x41 \\u0042 \\U0001F600 \\n \\t \\\" \\\\ \\/ \\e\"", "\"fold\n  ed\"", "\"cont\\\n  inued\"", "\"bad \\q\"", "\"open", "'open", "\"a\" b", "'a' # c",
  "!!js 5", "!!js", "!!js ''", "!!js [1]", "!!js {a: 1}", "!!js\n  - 1", "!!str 5", "!!int 5", "!!int x", "!!float 1.5", "!!bool true", "!!null null", "!!binary aGk=", "!!timestamp 2025-12-25", "!local x", "! 5", "!<tag:yaml.org,2002:js> x", "!!js &a x", "&a x", "*a", "&a", "!!set {a}", "!!omap [a: 1]",
  "|\n  literal\n    more\n  end\n", "|-\n  literal\n\n  end\n\n", "|+\n  literal\n\n", ">\n  folded\n  text\n\n  para\n    code\n  end\n", ">-\n  folded\n  text\n", ">+\n  folded\n\n", "|2-\n    two\n  end\n", "|1\n x\n", "|\n", "|-\n\n", "| # note\n  x\n", "|x\n  y\n", "|9\n  y\n", ">-\n\n  lead\n  text\n", ">-\n  tab\tx\n  \ty\n", "|\n   deep\n  less\n",
  "- a\n- b", "\n- a\n- - b\n  - c\n- d: 1\n  e: 2\n-\n- ''", "\n  - a\n  - b", "\n  x: 1\n  y:\n    z: 2", "\n  x: 1\n y: 2", "\n  ? x\n  : y", "\n  ? [a]\n  : y", "\n  'q k': 1\n  \"d k\": 2\n  5: 3\n  true: 4\n  : 5", "\n  x: 1\n  x: 2", "\n  - a\n  b: 1", "multi\n  line\n\n  plain", "multi\n  line: x", "@x", "`x", "%x", "-", "- ", "? x", "a\tb", "\ta", "# only comment", "a\n  # comment\n  b", "x\n---\ny", "\n  <<: {a: 1}", "\n  a: &x 1\n  b: *x"];

const fixed = ["", "[]", "[broken", "{}", "- id: other\n  name: other\n", "- a\n- b\n", "a: 1\n", "# comment\n- id: office-kit\n", "---\n[]\n", "%YAML 1.2\n---\n[]\n", "[]\n---\n[]\n", "[]\n...\n", "\ufeff[]", "- id: office-kit\r\n  name: '@deepseek-ai/dsh-office-kit'\r\n  config:\r\n    a: 1\r\n",
  row(""), row("") + row(""), row("").replace("@deepseek-ai/dsh-office-kit", "custom-office"), "- {id: office-kit, name: \"@deepseek-ai/dsh-office-kit\", config: {a: 1, b: [x]}}\n", "- id: !!js office-kit\n  name: '@deepseek-ai/dsh-office-kit'\n",
  ...["true", "false", "!!js false", "!!bool false", "'false'", "null", "", "[]"].map(value => row(`  disabled: ${value}\n`)),
  ...["{}", "[]", "null", "", "x", "!!js makeOfficeConfig()", "&config\n    timeoutMs: 20000", "{a: 1}", "{}\n  inject: {fs: {}}"].map(value => row(`  config: ${value}\n`)),
  ...['["/fonts/custom"]', "[]", "!!js '[\"/fonts/runtime\"]'", "null"].map(value => withConfig(`fontDirectories: ${value}\ntimeoutMs: 10000`)),
  ...["!!js computeTimeout()", "2147483647", "0", "-1", "null", "1.5", "1e6", "'17000'", "0x4000", "300000", "300000.0"].map(value => withConfig(`timeoutMs: ${value}`)),
  withConfig("timeoutMs: 1800000\nmaxQueuedJobs: 4\nmaxConcurrentConversions: 1"), withConfig("maxQueuedJobs: 9007199254740991"), withConfig("timeoutMs: 700000\nmaxConcurrentConversions: 3"), withConfig("<<: { timeoutMs: 20000 }"), withConfig("a:\n  <<: 1"),
  "- id: seed\n  config: &office\n    timeoutMs: 10000\n" + row("  config: *office\n"), "- &a x\n- *a\n" + row(""), "- *missing\n" + row(""),
  "- id: unrelated\n  name: example-provider\n  config:\n    request: true\n- name: '@deepseek-ai/dsh-office-kit'\n  id: office-kit\n  config:\n    outputDirectory: !!js >-\n      dshHomePath('office-kit', 'outputs')\n    maxReaders: 32\n    fontFallbacks: !!js '[\"sans\", \"serif\"]'\n  inject:\n    fs: {}\n    $libreoffice-kit: {}\n",
  row("  config:\n     a: 1\n     b: 2\n"), row("  config:\n  a: 1\n"), row("   config:\n     a: 1\n"), row("  config:\n    a: 1\n    # note\n"),
];

// As a dump writes it: folded at 80 columns, single quotes, expressions with a tag.
const expression = (text: string) => { const node = new Scalar(text); node.tag = "tag:yaml.org,2002:js"; return node; };
const dump = (config: unknown) => new Document([{ id: "web", name: "x" }, { id: "office-kit", name: "@deepseek-ai/dsh-office-kit", config }],
  { customTags: [{ tag: "tag:yaml.org,2002:js", resolve: (value: string) => value }] }).toString({ singleQuote: true, lineWidth: 80 });
const dumped = texts.flatMap(text => [dump({ value: text, list: [text, { [text]: text }], deep: { inner: { value: text } } }), dump({ expression: expression(text), list: [expression(text)] })]);
dumped.push(dump({ number: 1.5, whole: 3, big: 1e21, small: 1e-7, negative: -2, none: null, yes: true, no: false, empty: {}, items: [], nested: [[1, [2]], [{ a: [] }]] }));

const styles = texts.flatMap(text => (["PLAIN", "QUOTE_SINGLE", "QUOTE_DOUBLE", "BLOCK_LITERAL", "BLOCK_FOLDED"] as const).map(style =>
  stringify([{ id: "office-kit", name: "@deepseek-ai/dsh-office-kit", config: { value: text, [text]: 1, list: [text] } }], { defaultStringType: style, defaultKeyType: "PLAIN" })));

export const officeSources = [...fixed, ...values.map(value => withConfig(`value: ${value}\nafter: 1`)), ...values.map(value => withConfig(`list:\n  - ${value.replaceAll("\n", "\n  ")}\n  - last`)), ...dumped, ...styles];
