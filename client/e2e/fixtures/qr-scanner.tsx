import "../../src/styles.css";
import "../../src/brand-theme.css";
import "../../src/palette-tokens.css";
import { Capacitor } from "@capacitor/core";
import { StrictMode, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { PairingCode, PairingScanner } from "../../src/PairingCode.js";
import { qrPublicCertificate } from "./qr-public-certificate.js";
import { installAttachmentDropGuard } from "../../src/attachment-drop.js";
import { requestPhoneCamera, type CameraRequest } from "../../src/camera-stream.js";
const os = new URLSearchParams(location.search).get("os");
if (os) Capacitor.getPlatform = () => os;
function Fixture() {
  useEffect(installAttachmentDropGuard, []);
  const [open, setOpen] = useState(false), [received, setReceived] = useState(""), [count, setCount] = useState(0), camera = useRef<CameraRequest | undefined>(undefined);
  return <>{new URLSearchParams(location.search).has("invite") && <PairingCode payload={{ v: 1, kind: "connect", hubPublicKey: "A".repeat(48), routes: [{ name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: qrPublicCertificate }] }}/>}<button onClick={(event) => { event.currentTarget.focus(); setReceived(""); camera.current = requestPhoneCamera(); setOpen(true); }}>Open scanner</button><output data-count={count}>{received}</output>{open && <PairingScanner initialMode={new URLSearchParams(location.search).has("image") ? "image" : "scan"} camera={camera.current} receive={(payload) => { setReceived(JSON.stringify(payload)); setCount(value => value + 1); }} close={() => { camera.current?.release(); setOpen(false); }}/>}</>;
}
// Strict mode mounts twice in development, which would count every camera request twice.
createRoot(document.getElementById("root")!).render(os ? <Fixture/> : <StrictMode><Fixture/></StrictMode>);
