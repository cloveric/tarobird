import { Capacitor } from "@capacitor/core";
import { isDesktop, isElectron } from "./desktop-bridge.js";

/** Strict offline CSP for sandboxed standalone HTML previews when inline scripts are allowed. */
export const HTML_PREVIEW_CSP_SCRIPTS =
  "default-src 'none'; style-src 'unsafe-inline' data:; script-src 'unsafe-inline' 'unsafe-eval'; worker-src 'none'; child-src 'none'; img-src data: blob:; font-src data:; media-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

/** Strict offline CSP for static-only HTML previews (zero script execution). */
export const HTML_PREVIEW_CSP_STATIC =
  "default-src 'none'; style-src 'unsafe-inline' data:; script-src 'none'; worker-src 'none'; child-src 'none'; img-src data: blob:; font-src data:; media-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

/** WebRTC globals disabled non-configurably inside the guest realm before any user script runs.
 * CSP `connect-src 'none'` does not block WebRTC ICE/STUN/UDP networking, so the trusted
 * bootstrap removes these constructors and neutralizes nested frame creation as defense-in-depth. */
export const HTML_PREVIEW_WEBRTC_GLOBALS = [
  "RTCPeerConnection",
  "webkitRTCPeerConnection",
  "mozRTCPeerConnection",
  "RTCDataChannel",
  "RTCSessionDescription",
  "RTCIceCandidate",
  "RTCRtpSender",
  "RTCRtpReceiver",
  "RTCRtpTransceiver",
  "RTCDtlsTransport",
  "RTCIceTransport",
  "RTCSctpTransport",
  "RTCCertificate",
  "RTCStatsReport",
  "RTCDataChannelEvent",
  "RTCPeerConnectionIceEvent",
  "RTCTrackEvent",
  "RTCEncodedAudioFrame",
  "RTCEncodedVideoFrame",
] as const;

/** Trusted guest bootstrap injected before any user markup when `allowScripts` is true.
 * 1. Non-configurably clears WebRTC globals across globalThis/window/self prototype chains.
 * 2. Locks down iframe/frame/object/embed prototypes (`srcdoc`, `src`, `data`, `contentWindow`,
 *    `contentDocument`) and guards DOM mutation/HTML parsing sinks so guest scripts cannot
 *    spawn a nested `about:srcdoc` or `about:blank` realm with an unpatched `RTCPeerConnection`,
 *    nor dynamically inject DNS-prefetch links or referrer/refresh/CSP override metas. */
export const HTML_PREVIEW_BOOTSTRAP_SCRIPT = `(()=>{`
  + `"use strict";`
  + `const rtcNames=${JSON.stringify(HTML_PREVIEW_WEBRTC_GLOBALS)};`
  + `const def=Object.defineProperty,getDesc=Object.getOwnPropertyDescriptor,getProto=Object.getPrototypeOf,hasOwn=Object.prototype.hasOwnProperty,call=Function.prototype.call;`
  + `const setHas=Set.prototype.has,wsHas=WeakSet.prototype.has,wsAdd=WeakSet.prototype.add,reTest=RegExp.prototype.test;`
  + `const strTrim=String.prototype.trim,strLower=String.prototype.toLowerCase,strUpper=String.prototype.toUpperCase,strSplit=String.prototype.split,strLastIndexOf=String.prototype.lastIndexOf,strSlice=String.prototype.slice;`
  + `const seen=new Set();`
  + `for(const root of [globalThis,window,self]){`
  + `for(let obj=root;obj&&obj!==Object.prototype;obj=getProto(obj)){`
  + `if(call.call(setHas,seen,obj))continue;seen.add(obj);`
  + `for(let i=0;i<rtcNames.length;i++){const name=rtcNames[i];`
  + `if(obj===root||call.call(hasOwn,obj,name)){try{def(obj,name,{value:undefined,writable:false,configurable:false});}catch{}}`
  + `}}}`
  + `const blockedTags=new Set(["IFRAME","FRAME","FRAMESET","PORTAL","FENCEDFRAME","OBJECT","EMBED","BASE"]);`
  + `const blockedAttrTags=new Set(["IFRAME","FRAME","FRAMESET","PORTAL","FENCEDFRAME","OBJECT","EMBED"]);`
  + `const blockedContainerTags=new Set(["iframe","frameset","portal","fencedframe","object"]);`
  + `const blockedRels=/^(?:dns-prefetch|preconnect|prefetch|prerender|preload|modulepreload)$/i;`
  + `const blockedHttpEquiv=/^(?:content-security-policy|content-security-policy-report-only|x-dns-prefetch-control|refresh)$/i;`
  + `const referrerRe=/^referrer$/i;`
  + `const disallowedHtmlRe=/<\\s*(?:iframe|frame|frameset|portal|fencedframe|object|embed|base|link|meta)\\b/i;`
  + `const selector="iframe,frame,frameset,portal,fencedframe,object,embed,base,link,meta,template";`
  + `const nodeTypeGet=getDesc(Node.prototype,"nodeType")?.get;`
  + `const tagNameGet=getDesc(Element.prototype,"tagName")?.get;`
  + `const parentNodeGet=getDesc(Node.prototype,"parentNode")?.get;`
  + `const firstChildGet=getDesc(Node.prototype,"firstChild")?.get;`
  + `const nextSiblingGet=getDesc(Node.prototype,"nextSibling")?.get;`
  + `const templateContentGet=typeof HTMLTemplateElement!=="undefined"?getDesc(HTMLTemplateElement.prototype,"content")?.get:undefined;`
  + `const getAttr=Element.prototype.getAttribute,removeEl=Element.prototype.remove,cloneNode=Node.prototype.cloneNode;`
  + `const qsaEl=Element.prototype.querySelectorAll,qsaFrag=DocumentFragment.prototype.querySelectorAll,qsaDoc=Document.prototype.querySelectorAll;`
  + `const origCreateEl=Document.prototype.createElement,origAppendChild=Node.prototype.appendChild,origInsertBefore=Node.prototype.insertBefore,origReplaceChild=Node.prototype.replaceChild;`
  + `const lockProp=(proto,prop,val)=>{if(!proto)return;try{def(proto,prop,{get(){return val;},set(){},configurable:false});}catch{}};`
  + `const lockMethod=(proto,prop,fn)=>{if(!proto||typeof proto[prop]!=="function")return;try{def(proto,prop,{value:fn,writable:false,configurable:false});}catch{}};`
  + `if(typeof HTMLIFrameElement!=="undefined"){const p=HTMLIFrameElement.prototype;lockProp(p,"srcdoc","");lockProp(p,"src","");lockProp(p,"contentWindow",null);lockProp(p,"contentDocument",null);lockMethod(p,"getSVGDocument",()=>null);}`
  + `if(typeof HTMLFrameElement!=="undefined"){const p=HTMLFrameElement.prototype;lockProp(p,"src","");lockProp(p,"contentWindow",null);lockProp(p,"contentDocument",null);}`
  + `if(typeof HTMLObjectElement!=="undefined"){const p=HTMLObjectElement.prototype;lockProp(p,"data","");lockProp(p,"contentWindow",null);lockProp(p,"contentDocument",null);lockMethod(p,"getSVGDocument",()=>null);}`
  + `if(typeof HTMLEmbedElement!=="undefined"){const p=HTMLEmbedElement.prototype;lockProp(p,"src","");lockMethod(p,"getSVGDocument",()=>null);}`
  + `const getTag=(el)=>{if(!el||typeof el!=="object"||!nodeTypeGet||!tagNameGet)return "";try{if(call.call(nodeTypeGet,el)!==1)return "";return call.call(strUpper,String(call.call(tagNameGet,el)));}catch{return "";}};`
  + `const filterRel=(val)=>{const parts=call.call(strSplit,String(val||""),/\\s+/);let out="";for(let i=0;i<parts.length;i++){const tok=parts[i];if(tok&&!call.call(reTest,blockedRels,tok))out=out?out+" "+tok:tok;}return out;};`
  + `const hasBlockedRel=(val)=>{const parts=call.call(strSplit,call.call(strTrim,String(val||"")),/\\s+/);for(let i=0;i<parts.length;i++){if(parts[i]&&call.call(reTest,blockedRels,parts[i]))return true;}return false;};`
  + `const isBlockedEl=(el)=>{const tag=getTag(el);if(!tag)return false;if(call.call(setHas,blockedTags,tag))return true;`
  + `if(tag==="LINK"){try{return hasBlockedRel(call.call(getAttr,el,"rel"));}catch{return false;}}`
  + `if(tag==="META"){try{const he=call.call(strTrim,String(call.call(getAttr,el,"http-equiv")||""));const nm=call.call(strTrim,String(call.call(getAttr,el,"name")||""));return call.call(reTest,blockedHttpEquiv,he)||call.call(reTest,referrerRe,nm);}catch{return false;}}`
  + `return false;};`
  + `const isBlockedAttr=(el,name,value)=>{const tag=getTag(el);if(!tag)return false;const attr=call.call(strLower,String(name||""));`
  + `if(call.call(setHas,blockedAttrTags,tag)&&(attr==="srcdoc"||attr==="src"||attr==="data"))return true;`
  + `if(tag==="BASE"&&(attr==="href"||attr==="target"))return true;`
  + `if(tag==="LINK"&&attr==="rel"&&hasBlockedRel(value))return true;`
  + `if(tag==="LINK"&&attr==="href"&&isBlockedEl(el))return true;`
  + `if(tag==="META"){const val=call.call(strTrim,String(value||""));if(attr==="http-equiv"&&call.call(reTest,blockedHttpEquiv,val))return true;if(attr==="name"&&call.call(reTest,referrerRe,val))return true;}`
  + `return false;};`
  + `const scrubSubtree=(node)=>{if(!node||typeof node!=="object"||!nodeTypeGet)return false;let nt=0;try{nt=call.call(nodeTypeGet,node);}catch{return false;}`
  + `if(nt===1&&isBlockedEl(node))return true;`
  + `let list=null;try{if(nt===1){if(getTag(node)==="TEMPLATE"&&templateContentGet)scrubSubtree(call.call(templateContentGet,node));list=call.call(qsaEl,node,selector);}else if(nt===11){list=call.call(qsaFrag,node,selector);}else if(nt===9){list=call.call(qsaDoc,node,selector);}}catch{}`
  + `if(list){for(let i=list.length-1;i>=0;i--){const ch=list[i];if(getTag(ch)==="TEMPLATE"&&templateContentGet){scrubSubtree(call.call(templateContentGet,ch));}else if(isBlockedEl(ch)){try{call.call(removeEl,ch);}catch{}}}}`
  + `return false;};`
  + `const origSetAttr=Element.prototype.setAttribute;`
  + `lockMethod(Element.prototype,"setAttribute",function setAttribute(name,value){if(isBlockedAttr(this,name,value))return;return call.call(origSetAttr,this,name,value);});`
  + `const origSetAttrNS=Element.prototype.setAttributeNS;`
  + `lockMethod(Element.prototype,"setAttributeNS",function setAttributeNS(ns,name,value){const raw=String(name||"");const colon=call.call(strLastIndexOf,raw,":");const local=colon>=0?call.call(strSlice,raw,colon+1):raw;if(isBlockedAttr(this,local,value))return;return call.call(origSetAttrNS,this,ns,name,value);});`
  + `const origSetAttrNode=Element.prototype.setAttributeNode;`
  + `lockMethod(Element.prototype,"setAttributeNode",function setAttributeNode(attr){if(attr&&isBlockedAttr(this,attr.name,attr.value))return null;return call.call(origSetAttrNode,this,attr);});`
  + `const origSetAttrNodeNS=Element.prototype.setAttributeNodeNS;`
  + `lockMethod(Element.prototype,"setAttributeNodeNS",function setAttributeNodeNS(attr){if(attr&&isBlockedAttr(this,attr.localName||attr.name,attr.value))return null;return call.call(origSetAttrNodeNS,this,attr);});`
  + `if(typeof HTMLLinkElement!=="undefined"){`
  + `const origRelDesc=getDesc(HTMLLinkElement.prototype,"rel");`
  + `if(origRelDesc&&origRelDesc.get&&origRelDesc.set){try{def(HTMLLinkElement.prototype,"rel",{get(){return call.call(origRelDesc.get,this);},set(v){call.call(origRelDesc.set,this,filterRel(v));},configurable:false});}catch{}}`
  + `const origRelListDesc=getDesc(HTMLLinkElement.prototype,"relList");`
  + `if(origRelListDesc&&origRelListDesc.get&&typeof DOMTokenList!=="undefined"){const linkRelLists=new WeakSet();try{`
  + `def(HTMLLinkElement.prototype,"relList",{get(){const l=call.call(origRelListDesc.get,this);if(l&&typeof l==="object")call.call(wsAdd,linkRelLists,l);return l;},set(v){if(origRelListDesc.set)call.call(origRelListDesc.set,this,filterRel(v));},configurable:false});`
  + `const origAdd=DOMTokenList.prototype.add;lockMethod(DOMTokenList.prototype,"add",function add(){if(call.call(wsHas,linkRelLists,this)){const safe=[];for(let i=0;i<arguments.length;i++){const tok=String(arguments[i]);if(!call.call(reTest,blockedRels,tok))safe[safe.length]=tok;}if(!safe.length)return;return origAdd.apply(this,safe);}return origAdd.apply(this,arguments);});`
  + `const origToggle=DOMTokenList.prototype.toggle;lockMethod(DOMTokenList.prototype,"toggle",function toggle(tok,force){if(call.call(wsHas,linkRelLists,this)&&call.call(reTest,blockedRels,String(tok)))return false;return arguments.length>1?call.call(origToggle,this,tok,force):call.call(origToggle,this,tok);});`
  + `const origRep=DOMTokenList.prototype.replace;lockMethod(DOMTokenList.prototype,"replace",function replace(o,n){if(call.call(wsHas,linkRelLists,this)&&call.call(reTest,blockedRels,String(n)))return false;return call.call(origRep,this,o,n);});`
  + `const origValDesc=getDesc(DOMTokenList.prototype,"value");if(origValDesc&&origValDesc.get&&origValDesc.set){def(DOMTokenList.prototype,"value",{get(){return call.call(origValDesc.get,this);},set(v){call.call(origValDesc.set,this,call.call(wsHas,linkRelLists,this)?filterRel(v):v);},configurable:false});}`
  + `}catch{}}}`
  + `if(typeof HTMLMetaElement!=="undefined"){`
  + `const origHeDesc=getDesc(HTMLMetaElement.prototype,"httpEquiv");`
  + `if(origHeDesc&&origHeDesc.get&&origHeDesc.set){try{def(HTMLMetaElement.prototype,"httpEquiv",{get(){return call.call(origHeDesc.get,this);},set(v){if(!call.call(reTest,blockedHttpEquiv,call.call(strTrim,String(v))))call.call(origHeDesc.set,this,v);},configurable:false});}catch{}}`
  + `const origNameDesc=getDesc(HTMLMetaElement.prototype,"name");`
  + `if(origNameDesc&&origNameDesc.get&&origNameDesc.set){try{def(HTMLMetaElement.prototype,"name",{get(){return call.call(origNameDesc.get,this);},set(v){if(!call.call(reTest,referrerRe,call.call(strTrim,String(v))))call.call(origNameDesc.set,this,v);},configurable:false});}catch{}}}`
  + `lockMethod(Node.prototype,"appendChild",function appendChild(node){if(scrubSubtree(node))return node;return call.call(origAppendChild,this,node);});`
  + `lockMethod(Node.prototype,"insertBefore",function insertBefore(node,ref){if(scrubSubtree(node))return node;return call.call(origInsertBefore,this,node,ref);});`
  + `lockMethod(Node.prototype,"replaceChild",function replaceChild(node,oldChild){if(scrubSubtree(node)){try{if(oldChild&&parentNodeGet&&call.call(parentNodeGet,oldChild)===this)call.call(removeEl,oldChild);}catch{}return oldChild;}return call.call(origReplaceChild,this,node,oldChild);});`
  + `const filterNodes=(args)=>{const safe=[];for(let i=0;i<args.length;i++){const item=args[i];if(item&&typeof item==="object"&&scrubSubtree(item))continue;safe[safe.length]=item;}return safe;};`
  + `for(const proto of [Element.prototype,Document.prototype,DocumentFragment.prototype]){for(const method of ["append","prepend","replaceChildren"]){const orig=proto[method];if(typeof orig==="function")lockMethod(proto,method,function(){return orig.apply(this,filterNodes(arguments));});}}`
  + `for(const proto of [Element.prototype,typeof CharacterData!=="undefined"?CharacterData.prototype:null,typeof DocumentType!=="undefined"?DocumentType.prototype:null]){if(!proto)continue;for(const method of ["before","after","replaceWith"]){const orig=proto[method];if(typeof orig==="function")lockMethod(proto,method,function(){return orig.apply(this,filterNodes(arguments));});}}`
  + `const origInsertAdjEl=Element.prototype.insertAdjacentElement;`
  + `lockMethod(Element.prototype,"insertAdjacentElement",function insertAdjacentElement(pos,el){if(scrubSubtree(el))return null;return call.call(origInsertAdjEl,this,pos,el);});`
  + `const origInnerHTML=getDesc(Element.prototype,"innerHTML");`
  + `const parseDetached=(contextEl,html)=>{const holder=contextEl?call.call(cloneNode,contextEl,false):call.call(origCreateEl,document,"div");call.call(origInnerHTML.set,holder,html);const root=getTag(holder)==="TEMPLATE"&&templateContentGet?call.call(templateContentGet,holder):holder;scrubSubtree(root);return root;};`
  + `const moveChildren=(src,dest,beforeNode)=>{while(true){const ch=call.call(firstChildGet,src);if(!ch)break;if(beforeNode)call.call(origInsertBefore,dest,ch,beforeNode);else call.call(origAppendChild,dest,ch);}};`
  + `if(origInnerHTML&&origInnerHTML.get&&origInnerHTML.set){try{def(Element.prototype,"innerHTML",{get(){return call.call(origInnerHTML.get,this);},set(val){const str=String(val);if(!call.call(reTest,disallowedHtmlRe,str)){call.call(origInnerHTML.set,this,str);return;}const parsed=parseDetached(this,str);const target=getTag(this)==="TEMPLATE"&&templateContentGet?call.call(templateContentGet,this):this;call.call(origInnerHTML.set,this,"");moveChildren(parsed,target,null);},configurable:false});}catch{}}`
  + `const origOuterHTML=getDesc(Element.prototype,"outerHTML");`
  + `if(origOuterHTML&&origOuterHTML.get&&origOuterHTML.set&&origInnerHTML?.set){try{def(Element.prototype,"outerHTML",{get(){return call.call(origOuterHTML.get,this);},set(val){const str=String(val);if(!call.call(reTest,disallowedHtmlRe,str)){call.call(origOuterHTML.set,this,str);return;}const parent=call.call(parentNodeGet,this);if(!parent)return;const parsed=parseDetached(call.call(nodeTypeGet,parent)===1?parent:null,str);moveChildren(parsed,parent,this);call.call(removeEl,this);},configurable:false});}catch{}}`
  + `const origInsertAdjHtml=Element.prototype.insertAdjacentHTML;`
  + `if(typeof origInsertAdjHtml==="function"&&origInnerHTML?.set){lockMethod(Element.prototype,"insertAdjacentHTML",function insertAdjacentHTML(position,text){const str=String(text);if(!call.call(reTest,disallowedHtmlRe,str))return call.call(origInsertAdjHtml,this,position,str);const pos=call.call(strLower,String(position));if(pos==="beforebegin"||pos==="afterend"){const parent=call.call(parentNodeGet,this);if(!parent)return;const parsed=parseDetached(call.call(nodeTypeGet,parent)===1?parent:null,str);moveChildren(parsed,parent,pos==="beforebegin"?this:call.call(nextSiblingGet,this));}else if(pos==="afterbegin"||pos==="beforeend"){const parsed=parseDetached(this,str);moveChildren(parsed,this,pos==="afterbegin"?call.call(firstChildGet,this):null);}});}`
  + `if(typeof Element.prototype.setHTMLUnsafe==="function"&&origInnerHTML?.set){const origSetHtmlUnsafe=Element.prototype.setHTMLUnsafe;lockMethod(Element.prototype,"setHTMLUnsafe",function setHTMLUnsafe(html){const str=String(html);if(!call.call(reTest,disallowedHtmlRe,str))return call.call(origSetHtmlUnsafe,this,str);const parsed=parseDetached(this,str);const target=getTag(this)==="TEMPLATE"&&templateContentGet?call.call(templateContentGet,this):this;call.call(origInnerHTML.set,this,"");moveChildren(parsed,target,null);});}`
  + `if(typeof ShadowRoot!=="undefined"&&origInnerHTML?.set){const origShadowInner=getDesc(ShadowRoot.prototype,"innerHTML");if(origShadowInner&&origShadowInner.get&&origShadowInner.set){try{def(ShadowRoot.prototype,"innerHTML",{get(){return call.call(origShadowInner.get,this);},set(val){const str=String(val);if(!call.call(reTest,disallowedHtmlRe,str)){call.call(origShadowInner.set,this,str);return;}const parsed=parseDetached(null,str);call.call(origShadowInner.set,this,"");moveChildren(parsed,this,null);},configurable:false});}catch{}}`
  + `if(typeof ShadowRoot.prototype.setHTMLUnsafe==="function"&&origShadowInner?.set){const origShadowUnsafe=ShadowRoot.prototype.setHTMLUnsafe;lockMethod(ShadowRoot.prototype,"setHTMLUnsafe",function setHTMLUnsafe(html){const str=String(html);if(!call.call(reTest,disallowedHtmlRe,str))return call.call(origShadowUnsafe,this,str);const parsed=parseDetached(null,str);call.call(origShadowInner.set,this,"");moveChildren(parsed,this,null);});}}`
  + `if(typeof Range!=="undefined"){`
  + `const origFrag=Range.prototype.createContextualFragment;if(typeof origFrag==="function")lockMethod(Range.prototype,"createContextualFragment",function createContextualFragment(html){const frag=call.call(origFrag,this,html);scrubSubtree(frag);return frag;});`
  + `const origInsertNode=Range.prototype.insertNode;if(typeof origInsertNode==="function")lockMethod(Range.prototype,"insertNode",function insertNode(node){if(scrubSubtree(node))return;return call.call(origInsertNode,this,node);});`
  + `const origSurround=Range.prototype.surroundContents;if(typeof origSurround==="function")lockMethod(Range.prototype,"surroundContents",function surroundContents(node){if(scrubSubtree(node))return;return call.call(origSurround,this,node);});}`
  + `if(typeof DOMParser!=="undefined"&&typeof DOMParser.prototype.parseFromString==="function"){const origParse=DOMParser.prototype.parseFromString;lockMethod(DOMParser.prototype,"parseFromString",function parseFromString(str,type){const doc=call.call(origParse,this,str,type);scrubSubtree(doc);return doc;});}`
  + `if(typeof Document.parseHTMLUnsafe==="function"){const origParseUnsafe=Document.parseHTMLUnsafe;lockMethod(Document,"parseHTMLUnsafe",function parseHTMLUnsafe(html){const doc=call.call(origParseUnsafe,this,html);scrubSubtree(doc);return doc;});}`
  + `if(typeof Document.prototype.execCommand==="function"){const origExec=Document.prototype.execCommand;lockMethod(Document.prototype,"execCommand",function execCommand(cmd,ui,val){if(call.call(strLower,String(cmd))==="inserthtml"&&call.call(reTest,disallowedHtmlRe,String(val||"")))return false;return call.call(origExec,this,cmd,ui,val);});}`
  + `const origWrite=Document.prototype.write,readyStateGet=getDesc(Document.prototype,"readyState")?.get;`
  + `let writeBuf="";`
  + `const findEnd=(s,start)=>{let q=null;for(let i=start+1;i<s.length;i++){const c=s[i];if(q){if(c===q)q=null;}else if(c==='"'||c==="'"){q=c;}else if(c===">"){return i+1;}}return s.length;};`
  + `const stripWriteHtml=(s)=>{let out="",i=0,n=s.length;const low=call.call(strLower,s);while(i<n){if(s[i]==="<"){const end=findEnd(s,i),tag=call.call(strSlice,s,i,end);const m=/^<\\s*(\\/?)\\s*([a-z][a-z0-9-]*)/i.exec(tag);if(m){const isClose=m[1]==="/",tn=call.call(strLower,m[2]);if(call.call(setHas,blockedTags,call.call(strUpper,tn))||tn==="link"||tn==="meta"){if(!isClose&&call.call(setHas,blockedContainerTags,tn)){const closeNeedle="</"+tn;const ci=low.indexOf(closeNeedle,end);i=ci===-1?n:findEnd(s,ci);continue;}i=end;continue;}}out+=tag;i=end;continue;}out+=s[i++];}return out;};`
  + `const safeWrite=(doc,args,ln)=>{try{if(readyStateGet&&call.call(readyStateGet,doc)!=="loading")return;}catch{return;}let raw="";for(let i=0;i<args.length;i++)raw+=String(args[i]);const combined=writeBuf+raw+(ln?"\\n":"");if(call.call(strLastIndexOf,combined,"<")>call.call(strLastIndexOf,combined,">")){writeBuf=combined;return;}writeBuf="";call.call(origWrite,doc,call.call(reTest,disallowedHtmlRe,combined)?stripWriteHtml(combined):combined);};`
  + `lockMethod(Document.prototype,"open",function open(){return this;});`
  + `lockMethod(Document.prototype,"write",function write(){safeWrite(this,arguments,false);});`
  + `lockMethod(Document.prototype,"writeln",function writeln(){safeWrite(this,arguments,true);});`
  + `})();`;

const DOCTYPE_PREFIX = /^\s*<!doctype\b[^>]*>/i;
const SAFE_DOCTYPE = /^<!doctype\s+html(?:\s+(?:public|system)\s+["'][^"'<>]*["'](?:\s+["'][^"'<>]*["'])?)?\s*>$/i;
const DOCUMENT_SHELL_HINT = /<(?:html|head|body)\b/i;

const DISALLOWED_LINK_REL = /^(?:dns-prefetch|preconnect|prefetch|prerender|preload|modulepreload)$/i;
const DISALLOWED_META_HTTP_EQUIV = /^(?:content-security-policy|content-security-policy-report-only|x-dns-prefetch-control|refresh)$/i;
const DISALLOWED_CONTAINER_TAGS = new Set(["iframe", "frameset", "portal", "fencedframe", "object"]);
const DISALLOWED_VOID_TAGS = new Set(["frame", "embed", "base"]);
const RAWTEXT_TAGS = new Set(["script", "style", "title", "textarea", "xmp"]);

function stripDisallowedElements(root: ParentNode): void {
  for (const node of [...root.querySelectorAll("iframe, frame, frameset, portal, fencedframe, object, embed, base")]) {
    node.remove();
  }
  for (const link of [...root.querySelectorAll("link")]) {
    const rel = link.getAttribute("rel")?.toLowerCase().split(/\s+/) ?? [];
    if (rel.some((token) => DISALLOWED_LINK_REL.test(token))) {
      link.remove();
    }
  }
  for (const meta of [...root.querySelectorAll("meta")]) {
    const httpEquiv = meta.getAttribute("http-equiv")?.trim().toLowerCase() ?? "";
    const name = meta.getAttribute("name")?.trim().toLowerCase() ?? "";
    if (DISALLOWED_META_HTTP_EQUIV.test(httpEquiv) || name === "referrer") {
      meta.remove();
    }
  }
  for (const template of [...root.querySelectorAll("template")]) {
    stripDisallowedElements(template.content);
  }
}

function findTagEnd(html: string, start: number): number {
  let quote: string | null = null;
  for (let i = start + 1; i < html.length; i++) {
    const ch = html[i]!;
    if (quote) {
      if (ch === quote) quote = null;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === ">") {
      return i + 1;
    }
  }
  return html.length;
}

function decodeBasicHtmlEntities(value: string): string {
  return value.replace(/&#(?:x([0-9a-f]+)|(\d+));?/gi, (_match, hex?: string, dec?: string) => {
    const code = hex ? parseInt(hex, 16) : parseInt(dec ?? "", 10);
    return Number.isFinite(code) && code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : "";
  });
}

function parseTagAttributes(tag: string): Map<string, string> {
  const attrs = new Map<string, string>();
  let i = 1;
  const n = tag.length;
  while (i < n && !/[\s/>]/.test(tag[i]!)) i++;
  while (i < n) {
    while (i < n && /[\s/]/.test(tag[i]!)) i++;
    if (i >= n || tag[i] === ">") break;
    const nameStart = i;
    while (i < n && !/[\s=/>]/.test(tag[i]!)) i++;
    const name = tag.slice(nameStart, i).toLowerCase();
    if (!name) {
      i++;
      continue;
    }
    while (i < n && /\s/.test(tag[i]!)) i++;
    let value = "";
    if (tag[i] === "=") {
      i++;
      while (i < n && /\s/.test(tag[i]!)) i++;
      if (tag[i] === '"' || tag[i] === "'") {
        const quote = tag[i]!;
        i++;
        const valStart = i;
        while (i < n && tag[i] !== quote) i++;
        value = tag.slice(valStart, i);
        if (i < n && tag[i] === quote) i++;
      } else {
        const valStart = i;
        while (i < n && !/[\s>]/.test(tag[i]!)) i++;
        value = tag.slice(valStart, i);
      }
    }
    if (!attrs.has(name)) {
      attrs.set(name, decodeBasicHtmlEntities(value));
    }
  }
  return attrs;
}

function isDisallowedLinkTag(tag: string): boolean {
  const rel = parseTagAttributes(tag).get("rel")?.trim().toLowerCase() ?? "";
  if (!rel) return false;
  return rel.split(/\s+/).some((token) => DISALLOWED_LINK_REL.test(token));
}

function isDisallowedMetaTag(tag: string): boolean {
  const attrs = parseTagAttributes(tag);
  const httpEquiv = attrs.get("http-equiv")?.trim().toLowerCase() ?? "";
  const name = attrs.get("name")?.trim().toLowerCase() ?? "";
  return DISALLOWED_META_HTTP_EQUIV.test(httpEquiv) || name === "referrer";
}

function findMatchingCloseEnd(html: string, lower: string, tagName: string, searchFrom: number): number {
  const n = html.length;
  const closeNeedle = `</${tagName}`;
  if (tagName === "iframe") {
    let pos = searchFrom;
    while (pos < n) {
      const idx = lower.indexOf(closeNeedle, pos);
      if (idx === -1) return n;
      const after = html[idx + closeNeedle.length];
      if (after === undefined || /[\s/>]/.test(after)) {
        return findTagEnd(html, idx);
      }
      pos = idx + closeNeedle.length;
    }
    return n;
  }
  let depth = 1;
  let i = searchFrom;
  while (i < n && depth > 0) {
    if (html.startsWith("<!--", i)) {
      const end = html.indexOf("-->", i + 4);
      i = end === -1 ? n : end + 3;
      continue;
    }
    if (html[i] === "<") {
      const tagEnd = findTagEnd(html, i);
      const openMatch = /^<([a-z][a-z0-9-]*)(?=[\s/>]|$)/i.exec(html.slice(i, tagEnd));
      if (openMatch && openMatch[1]!.toLowerCase() === tagName) {
        depth++;
        i = tagEnd;
        continue;
      }
      const closeMatch = /^<\/([a-z][a-z0-9-]*)(?=[\s/>]|$)/i.exec(html.slice(i, tagEnd));
      if (closeMatch && closeMatch[1]!.toLowerCase() === tagName) {
        depth--;
        i = tagEnd;
        continue;
      }
      i = tagEnd;
      continue;
    }
    i++;
  }
  return i;
}

/** Comment- and rawtext-aware HTML sanitizer used when DOMParser is unavailable (Node tests).
 * Skips comments and rawtext tags (`script`, `style`, `title`, `textarea`, `xmp`) while still
 * stripping disallowed meta/base/resource-hint link/frame/embed tags, including inside `<template>`. */
function stripDisallowedHtmlWithoutDom(html: string): string {
  let out = "";
  let i = 0;
  const n = html.length;
  const lower = html.toLowerCase();
  while (i < n) {
    if (html.startsWith("<!--", i)) {
      const end = html.indexOf("-->", i + 4);
      const endPos = end === -1 ? n : end + 3;
      out += html.slice(i, endPos);
      i = endPos;
      continue;
    }
    if (html[i] === "<") {
      const closeTag = /^<\/([a-z][a-z0-9-]*)(?=[\s/>]|$)/i.exec(html.slice(i));
      if (closeTag) {
        const tagEnd = findTagEnd(html, i);
        const tagName = closeTag[1]!.toLowerCase();
        if (DISALLOWED_CONTAINER_TAGS.has(tagName) || DISALLOWED_VOID_TAGS.has(tagName)) {
          i = tagEnd;
          continue;
        }
        out += html.slice(i, tagEnd);
        i = tagEnd;
        continue;
      }
      const openTag = /^<([a-z][a-z0-9-]*)(?=[\s/>]|$)/i.exec(html.slice(i));
      if (openTag) {
        const tagName = openTag[1]!.toLowerCase();
        const tagEnd = findTagEnd(html, i);
        if (RAWTEXT_TAGS.has(tagName)) {
          const closeNeedle = `</${tagName}`;
          let searchPos = tagEnd;
          let endPos = n;
          while (searchPos < n) {
            const closeIdx = lower.indexOf(closeNeedle, searchPos);
            if (closeIdx === -1) break;
            const after = html[closeIdx + closeNeedle.length];
            if (after === undefined || /[\s/>]/.test(after)) {
              endPos = findTagEnd(html, closeIdx);
              break;
            }
            searchPos = closeIdx + closeNeedle.length;
          }
          out += html.slice(i, endPos);
          i = endPos;
          continue;
        }
        if (DISALLOWED_CONTAINER_TAGS.has(tagName)) {
          i = findMatchingCloseEnd(html, lower, tagName, tagEnd);
          continue;
        }
        if (DISALLOWED_VOID_TAGS.has(tagName)) {
          i = tagEnd;
          continue;
        }
        const tag = html.slice(i, tagEnd);
        if (tagName === "link" && isDisallowedLinkTag(tag)) {
          i = tagEnd;
          continue;
        }
        if (tagName === "meta" && isDisallowedMetaTag(tag)) {
          i = tagEnd;
          continue;
        }
        out += tag;
        i = tagEnd;
        continue;
      }
    }
    out += html[i];
    i++;
  }
  return out;
}

/** Only explicit .html / .htm filenames route to rendered HTML preview. */
export function isHtmlFilename(name: string): boolean {
  return /\.html?$/i.test(name.trim());
}

/** Reuses the native Capacitor subframe bridge isolation guard from Widget.tsx.
 * On older native mobile builds without the native subframe guard, returns false
 * so HtmlReader degrades cleanly to sandbox="" (static HTML/CSS only). */
export function canRunSandboxedHtmlScripts(): boolean {
  if (!Capacitor.isNativePlatform()) return true;
  if (typeof document === "undefined" || !document.querySelector('meta[name="tarobot-widget-guard"][content="1"]')) {
    return false;
  }
  if (["android", "ios"].includes(Capacitor.getPlatform())) {
    try {
      return (window as unknown as { tarobotWidgetIsolation?: { supported(): boolean } })
        .tarobotWidgetIsolation?.supported() === true;
    } catch {
      return false;
    }
  }
  return true;
}

/** Resolves the fixed offline sandbox relay shell URL per runtime, matching Widget.tsx. */
export function resolveHtmlPreviewSandboxSrc(): string {
  if (isElectron()) return "tarobot-widget://sandbox/html-preview-sandbox.html";
  if (isDesktop()) {
    return typeof navigator !== "undefined" && navigator.userAgent.includes("Windows")
      ? "http://widget.localhost/html-preview-sandbox.html"
      : "widget://localhost/html-preview-sandbox.html";
  }
  return new URL("html-preview-sandbox.html", document.baseURI).href;
}

/** Wraps/hardens untrusted HTML with our strict offline CSP, DNS-prefetch off,
 * no-referrer meta tags, and (when scripts are allowed) the WebRTC + nested-frame
 * lockdown bootstrap script, while stripping untrusted CSP/referrer/refresh/DNS
 * metas, `<base>`, resource-hint `<link>`, and nested frame/embed tags (including
 * inside `<template>`).
 * Uses the real HTML5 `DOMParser` in browser runtimes and a comment/rawtext-aware
 * scanner fallback in non-DOM runtimes (Node tests). */
export function prepareHtmlPreviewDocument(rawHtml: string, options: { allowScripts: boolean }): string {
  const csp = options.allowScripts ? HTML_PREVIEW_CSP_SCRIPTS : HTML_PREVIEW_CSP_STATIC;
  const cleaned = rawHtml.replace(/^\uFEFF/, "");
  const doctypeMatch = DOCTYPE_PREFIX.exec(cleaned);
  const doctype = doctypeMatch && SAFE_DOCTYPE.test(doctypeMatch[0].trim())
    ? doctypeMatch[0].trim()
    : "<!doctype html>";
  const bodySource = doctypeMatch ? cleaned.slice(doctypeMatch[0].length) : cleaned;
  const isBareFragment = !doctypeMatch && !DOCUMENT_SHELL_HINT.test(cleaned);

  if (typeof DOMParser !== "undefined") {
    const doc = new DOMParser().parseFromString(`${doctype}\n${bodySource}`, "text/html");
    stripDisallowedElements(doc);
    let head = doc.head;
    if (!head) {
      head = doc.createElement("head");
      doc.documentElement.prepend(head);
    }
    for (const attr of [...head.attributes]) {
      head.removeAttribute(attr.name);
    }
    for (const attr of [...doc.documentElement.attributes]) {
      if (/^on/i.test(attr.name)) doc.documentElement.removeAttribute(attr.name);
    }
    const prepended: Node[] = [];
    if (isBareFragment) {
      const charsetMeta = doc.createElement("meta");
      charsetMeta.setAttribute("charset", "utf-8");
      prepended.push(charsetMeta);
    }
    const cspMeta = doc.createElement("meta");
    cspMeta.setAttribute("http-equiv", "Content-Security-Policy");
    cspMeta.setAttribute("content", csp);
    const dnsMeta = doc.createElement("meta");
    dnsMeta.setAttribute("http-equiv", "x-dns-prefetch-control");
    dnsMeta.setAttribute("content", "off");
    const referrerMeta = doc.createElement("meta");
    referrerMeta.setAttribute("name", "referrer");
    referrerMeta.setAttribute("content", "no-referrer");
    prepended.push(cspMeta, dnsMeta, referrerMeta);
    if (options.allowScripts) {
      const bootstrapScript = doc.createElement("script");
      bootstrapScript.textContent = HTML_PREVIEW_BOOTSTRAP_SCRIPT;
      prepended.push(bootstrapScript);
    }
    if (isBareFragment) {
      const viewportMeta = doc.createElement("meta");
      viewportMeta.setAttribute("name", "viewport");
      viewportMeta.setAttribute("content", "width=device-width,initial-scale=1");
      prepended.push(viewportMeta);
    }
    head.prepend(...prepended);
    return `${doctype}${doc.documentElement.outerHTML}`;
  }

  const bootstrapTag = options.allowScripts ? `<script>${HTML_PREVIEW_BOOTSTRAP_SCRIPT}</script>` : "";
  const securityPrefix =
    `<meta http-equiv="Content-Security-Policy" content="${csp}">`
    + `<meta http-equiv="x-dns-prefetch-control" content="off">`
    + `<meta name="referrer" content="no-referrer">`
    + bootstrapTag;
  const sanitized = stripDisallowedHtmlWithoutDom(bodySource);
  if (doctypeMatch) {
    return `${doctype}${securityPrefix}\n${sanitized}`;
  }
  if (!isBareFragment) {
    return `<!doctype html>${securityPrefix}\n${sanitized}`;
  }
  return `<!doctype html><html><head><meta charset="utf-8">${securityPrefix}<meta name="viewport" content="width=device-width,initial-scale=1"></head><body>${sanitized}</body></html>`;
}
