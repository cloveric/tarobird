import { randomBytes } from "node:crypto";

type Language = "zh" | "en" | "ja";
const TEXT = {
  zh: { title: (name: string) => `把 ${name} 连到 TaroBird`, open: "在电脑或手机上打开 TaroBird，核对这 6 位数字，对得上再点「允许」。", computer: "要连接的电脑", back: "允许后回到", waiting: "等你在 TaroBird 里确认…", done: "已允许，正在回去…", rejected: "没有允许这次连接。这个页面可以关了。", expired: "时间过了。请回到刚才的助手里重新连接。", offline: "连不上这台电脑，正在重试…", failed: "这次连接没法继续", hint: "请回到刚才的助手里，把连接地址重新填一遍再试。" },
  en: { title: (name: string) => `Connect ${name} to TaroBird`, open: "Open TaroBird on your computer or phone and compare these six digits. Choose Allow only if they match.", computer: "Computer", back: "Then back to", waiting: "Waiting for you in TaroBird…", done: "Allowed. Taking you back…", rejected: "This connection was not allowed. You can close this page.", expired: "This request has expired. Start again from your assistant.", offline: "This computer cannot be reached. Trying again…", failed: "This connection cannot continue", hint: "Go back to your assistant, enter the connection address again, and retry." },
  ja: { title: (name: string) => `${name} を TaroBird に接続`, open: "パソコンかスマホで TaroBird を開き、この 6 桁の数字を確認してください。同じときだけ「許可」を選びます。", computer: "接続先のパソコン", back: "許可後の戻り先", waiting: "TaroBird での確認を待っています…", done: "許可されました。戻ります…", rejected: "この接続は許可されませんでした。このページは閉じてかまいません。", expired: "時間切れです。アシスタントからもう一度接続してください。", offline: "このパソコンに接続できません。再試行しています…", failed: "この接続を続けられません", hint: "アシスタントに戻り、接続アドレスを入れ直してもう一度お試しください。" },
} as const;

/** The first listed language this page has; English otherwise. */
export function pageLanguage(header: string | undefined): Language {
  for (const part of (header ?? "").toLowerCase().split(",")) {
    const code = part.trim().slice(0, 2);
    if (code === "zh" || code === "ja" || code === "en") return code;
  }
  return "en";
}
const escape = (value: string): string => value.replace(/[&<>"']/g, character => `&#${character.charCodeAt(0)};`);
const STYLE = `:root{color-scheme:light}*{box-sizing:border-box}body{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:#faf8f5;color:#171717;font:16px/1.6 -apple-system,BlinkMacSystemFont,"PingFang SC","Hiragino Sans","Microsoft YaHei","Segoe UI",sans-serif}main{width:100%;max-width:420px;padding:32px 28px;background:#fff;border:1px solid #ece6de;border-radius:20px;text-align:center}h1{margin:0 0 10px;font-size:21px;line-height:1.4}p{margin:0;color:#6b645c;font-size:15px}.code{display:flex;justify-content:center;gap:8px;margin:26px 0 24px;font-variant-numeric:tabular-nums}.code b{width:44px;padding:9px 0;border-radius:12px;background:#fdeedd;color:#8a4b12;font-size:27px;line-height:1.3}.code b:nth-child(4){margin-left:10px}dl{margin:0 0 20px;padding:4px 16px;border-radius:14px;background:#faf8f5;font-size:14px;text-align:left}dl div{display:flex;justify-content:space-between;gap:16px;padding:8px 0}dl div+div{border-top:1px solid #ece6de}dt{color:#6b645c;white-space:nowrap}dd{margin:0;overflow-wrap:anywhere;text-align:right}#state{min-height:24px}`;

export type AssistantPage = { html: string; policy: string };
function page(language: Language, body: string, script = ""): AssistantPage {
  const nonce = randomBytes(18).toString("base64");
  return {
    html: `<!doctype html><html lang="${language}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>TaroBird</title><style nonce="${nonce}">${STYLE}</style></head><body><main>${body}</main>${script ? `<script nonce="${nonce}">${script}</script>` : ""}</body></html>`,
    policy: `default-src 'none'; style-src 'nonce-${nonce}'; script-src 'nonce-${nonce}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`,
  };
}
export function assistantFailurePage(language: Language, code: string): AssistantPage {
  const text = TEXT[language];
  return page(language, `<h1>${text.failed}</h1><p>${text.hint}</p><p><br><small>${escape(code)}</small></p>`);
}
/** Shows the digits to compare and waits. The page can neither approve nor
 * change anything; the App does that with the owner device's own key. On a
 * phone it is in the background meanwhile, so it asks again when shown. */
export function assistantCodePage(language: Language, input: { name: string; host: string; returnsTo: string; code: string; statusPath: string; key: string }): AssistantPage {
  const text = TEXT[language];
  const body = `<h1>${escape(text.title(input.name))}</h1><p>${text.open}</p><div class="code" role="text" aria-label="${input.code}">${[...input.code].map(digit => `<b aria-hidden="true">${digit}</b>`).join("")}</div><dl><div><dt>${text.computer}</dt><dd>${escape(input.host)}</dd></div><div><dt>${text.back}</dt><dd>${escape(input.returnsTo)}</dd></div></dl><p id="state" role="status">${text.waiting}</p>`;
  const data = JSON.stringify({ path: input.statusPath, key: input.key, waiting: text.waiting, done: text.done, rejected: text.rejected, expired: text.expired, offline: text.offline }).replaceAll("<", "\\u003c");
  return page(language, body, `(()=>{const d=${data},s=document.getElementById("state");let timer,ended=false,asking=false;const next=()=>{clearTimeout(timer);if(!ended)timer=setTimeout(check,1500)};document.addEventListener("visibilitychange",()=>{if(!document.hidden&&!ended)check()});async function check(){if(asking)return;asking=true;clearTimeout(timer);try{const r=await fetch(d.path,{headers:{"X-Request-Key":d.key},cache:"no-store"});const v=await r.json();if(v.state==="approved"){ended=true;s.textContent=d.done;location.replace(v.location)}else if(v.state==="rejected"){ended=true;s.textContent=d.rejected;if(v.location)location.replace(v.location)}else if(v.state==="expired"){ended=true;s.textContent=d.expired}else s.textContent=d.waiting}catch{s.textContent=d.offline}finally{asking=false;next()}}next()})()`);
}
