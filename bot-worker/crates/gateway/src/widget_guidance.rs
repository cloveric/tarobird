//! `src/gateway/widget-guidance.ts`. Models follow these texts word for word:
//! change them only together with the TypeScript.

macro_rules! format_policy {
    () => {
        "Use HTML by default; report only on explicit user request, overriding older tool advice."
    };
}

macro_rules! fence {
    () => {
        r#"```tool-call
{"name":"send.widget","payload":{"title":"Title","summary":"Summary","html":"<section>...</section>"}}
```"#
    };
}

/// Shared format policy; also overrides descriptions persisted in older native threads.
pub const WIDGET_FORMAT_POLICY: &str = format_policy!();

/// Complete fallback envelope; shared by standing and on-demand guidance.
pub const WIDGET_COMPATIBILITY_FENCE: &str = fence!();

/// Compatibility recipe, only for an explicit request for the structured report format.
pub const REPORT_COMPATIBILITY_GUIDANCE: &str = r#"Only when the user explicitly asks for the structured report format (asking for a written report, analysis report, 报告 or 周报 does not), publish {title,summary,report} instead of html, once: through app_show_widget when its schema lists report, otherwise with the same send.widget fence. Report schema: {version:1,columns:["Date","Done"],rows:[["Mon",2]],chart?:{kind:"bar"|"line",category:0,values:[1],unit?},timeline?:{date:0,title:1,detail?:2},metrics?:[{label:"Total",column:1,operation:"sum"|"average"|"min"|"max"|"count",unit?}],source?,note?}. Column indexes are zero-based; rows match columns; cells are strings, finite numbers or null (missing: skipped by sum/average/min/max, counted by count); chart values and numeric metrics need numeric columns. At most one chart or timeline, 12 columns, 200 rows (60 with a chart), four chart values, four metrics and 64 KiB; no other fields."#;

/// Host-owned facts for authoring HTML widgets, shared by every engine and the
/// headless CLI. Design is left to the author.
pub const WIDGET_GUIDANCE: &str = concat!(
    format_policy!(),
    r#"
Publish with app_show_widget({title,summary,html}) when advertised, otherwise once with exactly this fence:
"#,
    fence!(),
    r#"
Only tool-call fences execute. Each call posts a new message. summary is plain text shown where the widget cannot run.
html is an HTML fragment (no <html>, <head> or <meta>) up to 128 KiB UTF-8 with <style>, SVG and classic <script>. It is self-contained and has no network: nothing external loads (no http/https images, media, fonts, stylesheets or scripts; embed images and fonts as data: URLs and write styles and scripts inline), and fetch, XMLHttpRequest, EventSource and WebSocket are blocked. Frames, navigation, downloads, browser storage and App/host APIs are unavailable.
Scripts run in a Worker against a virtual DOM; the page shows sanitized snapshots of it. Standard DOM methods (querySelector, innerHTML, classList, style, createElementNS), DOM events, timers and ResizeObserver work; libraries that need canvas or real layout do not. Handlers run asynchronously: preventDefault cannot stop scrolling, wheel or checkbox changes. getBoundingClientRect, clientWidth and offsetWidth return the last box ResizeObserver reported (else the whole frame). Unavailable: canvas/WebGL, modules, getBBox, getScreenCTM, offsetLeft/Top, scrollY, IntersectionObserver, element.animate, dialog.showModal, implicit id globals, touch events (use pointer events), file inputs and contenteditable. getComputedStyle returns only inline styles and theme variables. Forms: call preventDefault in submit handlers and use form.elements.name (form.name and :invalid do not work). A scripted widget may have at most 2,048 elements (else only static markup shows); a script blocking for about two seconds is stopped, and one that keeps failing stays paused until the user retries.
The frame is as wide as the chat (down to about 280 px) and as tall as its content up to 720 px, then scrolls, so vh and percentage heights have nothing fixed to fill. Hidden widgets stop and restart when shown. Optional: tarobot.state.initial and tarobot.state.set(value) keep up to 16 KiB of JSON across restarts (call set synchronously in handlers); await tarobot.prompt.compose(text) from a user click puts text into the chat input and returns true only if inserted; it never sends.
Choose the visual style and colours freely to suit the content. Keep the information clear and easy to read.
The chat may be light or dark. CSS light-dark() and prefers-color-scheme follow the chat theme. The window receives a tarobot:theme event on change. SVG paints black unless given a fill. A widget with its own colours that does not follow the theme gets a light canvas (dark if its outermost element has a dark background)."#
);
