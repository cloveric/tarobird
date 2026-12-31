import bird from "./assets/bot-mascots/pastel-phoenix.webp";
import fox from "./assets/bot-mascots/pastel-fox.webp";

export function RelayDiagram() {
  return <div className="relay-art" aria-hidden="true">
    <svg viewBox="0 0 246 102" width="246" height="102" fill="none" strokeLinecap="round" strokeLinejoin="round">
    <g stroke="#d7d4ca" strokeWidth="1.3"><path d="M16 16v6m-3-3h6M207 13v8m-4-4h8M155 80v6m-3-3h6M71 88h-5"/><circle cx="164" cy="14" r="1.5"/><circle cx="68" cy="10" r="1.5"/></g>
    <g stroke="#dc9954" strokeWidth="1.65" strokeDasharray="2.2 4"><path d="M53 50Q65 29 96 32M146 32Q164 30 178 49"/></g>
    <g stroke="#9d978f" strokeWidth="1.45" fill="#fff"><rect x="20" y="30" width="36" height="60" rx="7"/><path d="M34 35h8M35 85h6"/><rect x="167" y="39" width="65" height="45" rx="5"/><path d="M162 83h75l-3 5h-69z"/><path d="M193 83h13" strokeWidth="2.6"/>
    <path d="M111 52H96a13 13 0 0 1-1-26 20 20 0 0 1 38-3 15 15 0 1 1 6 29h-28z" fill="#fff8eb" stroke="#d2a26b"/></g>
    <g fill="white" stroke="#b87938" strokeWidth="1.5"><rect x="101" y="32" width="34" height="12" rx="3.2"/><rect x="101" y="47" width="34" height="12" rx="3.2"/><path d="M107 38h5M107 53h5"/><circle cx="128" cy="38" r="1" fill="#c38544"/><circle cx="128" cy="53" r="1" fill="#c38544"/></g>
    <path d="M27 94h21m129 0h45" stroke="#e6e0d8" strokeWidth="2"/></svg>
    <img src={bird} width="29" height="29" alt=""/>
    <img src={fox} width="33" height="33" alt=""/>
  </div>;
}
