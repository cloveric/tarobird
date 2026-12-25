/** HTML fragments for the widget check: hand-written corner cases, and random
 * markup built from pieces that trip tokenizers. */
import { validateWidget } from "../../src/runtime/widget.js";

export type Case = { html: string; error: string | null };

export function judge(html: string): Case {
  try { validateWidget({ title: "t", summary: "s", html }); return { html, error: null }; }
  catch (error) { return { html, error: (error as Error).message }; }
}

export function generator(seed: number) {
  let state = seed >>> 0;
  const next = () => { state = (state + 0x6d2b79f5) >>> 0; let t = state; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  const pick = <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)]!;
  return { next, pick };
}

const pieces = [
  "<script>", "</script>", "</script >", "</SCRIPT\n>", "</script/>", "<script/>", "<script ", "<ScRiPt>", "</scrip>", "</", "<", ">", "/>", "<!--", "-->", "--!>", "<!-->", "<!--->", "<!", "<!d", "<!doctype html>", "<![CDATA[", "]]>", "<?php", "?>",
  "<style>", "</style>", "<title>", "</title>", "<textarea>", "</textarea>", "<xmp>", "</xmp>", "<noembed>", "</noembed>", "<noframes>", "</noframes>", "<plaintext>", "<svg>", "</svg>", "<svg/>", "<math>", "</math>", "<foreignObject>", "</foreignobject>", "<desc>", "<mi>", "</mi>", "<g/>",
  "<p>", "</p>", "<form>", "</form>", "<br>", "</br>", "<div>", "</div>", "<li>", "<select>", "<option>", "<table><tr><td>", "</table>", "<body>", "<head>", "<image>", "<img src=x>", "<input ",
  "<button onclick=\"a(;\">", "<button onclick='ok()'>", "<a onclick=b(;>", "<a onclick=ok()>", "<i OnLoad=\"x &amp;&amp; y\">", "<i onload=\"x &amp;&amp; \">", "<i onload='&quot;a&quot' onload='('>", "<i onload>", "<i onload=''>", "<i onload = 'c d'>", "<i on-x='('>", "<i data-onclick='('>", "<i x=\"", "<i x='", "<i =onclick='('>", "<i/onclick='('>", "<i\tonclick\n=\n'('\n>",
  "let a = 1;", "let a = ;", "}", "a &lt; b;", "a < b;", "'<p>';", "// c\n", "\n", " ", "x", "&amp;", "&#40;", "&notit;", "\"", "'", "=", "/", "return 1;", "`", "é", "中",
] as const;

export function markup(random: ReturnType<typeof generator>): string {
  return Array.from({ length: 1 + Math.floor(random.next() * 9) }, () => random.pick(pieces)).join("");
}

export const written = [
  "<script>throw new Error('x')</script>", "<script>const x = ;</script>", "<script>const good = 1;</script><script>\nconst broken = ;</script>",
  "<button onclick=\"const broken = ;\">Go</button>", "<button onclick=\"return false\">Go</button>", "<script>return 1</script>", "<script>await x</script>", "<script>async () => { await x }</script>",
  "<script>import x from 'y'</script>", "<script>export const x = 1</script>", "<script>import('x')</script>", "<script>let a; let a;</script>", "<script>let a; var a;</script>", "<script>const a</script>", "<script>break;</script>",
  "<script>/(/</script>", "<script>/a/gg</script>", "<script>/(?<n>a)\\k<m>/</script>", "<script>'use strict'; with (a) {}</script>", "<script>with (a) {}</script>", "<script>'use strict'; 010</script>", "<script>010</script>",
  "<script>class A { #x; m() { return this.#y } }</script>", "<script>class A { constructor(){} constructor(){} }</script>", "<script>super()</script>", "<script>new.target</script>", "<script>function f(a,a){'use strict'}</script>", "<script>a: a: 1</script>", "<script>1 = 2</script>", "<script>({a:1, get b(){return 1}, async *c(){}})</script>",
  "<script><!-- old\nlet a = 1;\n--> trailer</script>", "<script>a\r\nb\rc\n;;;)</script>", "<script>a\u2028)</script>", "<script>var let = 1, yield = 2, static = 3, await = 4;</script>", "<script>`${</script>", "<script>`${a}`</script>", "<script>a?.b ?? c</script>", "<script>a ?? b || c</script>", "<script>-1 ** 2</script>", "<script>for (const x of y) {} for await (const x of y) {}</script>",
  "<script>delete x; 'use strict'</script>", "<script>'use strict'; delete x</script>", "<script>let [a, a] = []</script>", "<script>try {} catch (e) { let e }</script>", "<script>try {} catch (e) { var e }</script>", "<script>switch (1) { case 1: let a; case 2: let a }</script>", "<script>if (1) function f(){}</script>", "<script>while (1) function f(){}</script>", "<script>label: function f(){}</script>",
  "<script>using x = y</script>", "<script>{ using x = y }</script>", "<script>\"\\u{110000}\"</script>", "<script>1_000 + 1__0</script>", "<script>0b12</script>", "<script>'a\nb'</script>", "<script>@dec class A {}</script>", "<script>let x: number = 1</script>", "<script>type A = string</script>", "<script>enum E {}</script>", "<script>a as b</script>", "<script><div/></script>",
  "<script type='module'>x</script>", "<script type='text/JavaScript'>x</script>", "<script type='application/json'>{}</script>", "<script src='https://example.com/x.js'></script>", "<script src=''>x</script>", "<script type=''>x</script>", "<script>x(", "<script", "<iframe src=x></iframe>", "<link rel=x>", "<meta charset=utf-8>", "<base href=/>", "<embed>", "<object></object>", "<frame>",
  "<svg><script>a &lt; b</script></svg>", "<svg><script><![CDATA[ a < b ]]></script></svg>", "<svg><script/>)</svg>", "<title><script>)</script></title>", "<div onclick='&#x28;'>", "<div onclick=\"alert(&quot;x&quot;)\">", "<p onmouseover='this.x=1;//'>", "<p onmouseover='this.x=1;/*'>", "<p onclick='}); (function(){'>",
];
