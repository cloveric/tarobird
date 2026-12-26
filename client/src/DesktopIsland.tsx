import { useEffect, useRef } from "react";
import { useAvatarMotion } from "./avatar-motion.js";
import { electronBridge, invoke } from "./desktop-bridge.js";
import { DesktopIslandFeed, type IslandAction, type IslandInput } from "./desktop-island.js";
import { useDesktopIsland } from "./desktop-island-setting.js";
import { useLocale } from "./i18n.js";

const ACTS = ["allow", "deny", "reply", "read"];
/** Feeds the desktop island while it is on, and carries out what is pressed there. */
export function DesktopIsland(props: Omit<IslandInput, "motion">) {
  const { enabled } = useDesktopIsland(), motion = useAvatarMotion(), locale = useLocale();
  const feed = useRef<DesktopIslandFeed | undefined>(undefined);
  useEffect(() => {
    if (!enabled) return;
    const current = feed.current = new DesktopIslandFeed(args => invoke("desktop_island", args));
    const stop = electronBridge().on("desktop-island", payload => {
      const event = payload as ({ type?: unknown } & IslandAction) | null;
      if (event?.type !== "action" || !ACTS.includes(event.act)) return;
      void current.act(event).catch(() => false).then(ok => invoke("desktop_island", { action: "result", id: event.id, ok })).catch(() => undefined);
    });
    return () => { stop(); current.close(); if (feed.current === current) feed.current = undefined; };
  }, [enabled]);
  const { entries, directories, localHostKey, ready } = props;
  useEffect(() => { feed.current?.update({ entries, directories, localHostKey, ready, motion }); }, [enabled, entries, directories, localHostKey, ready, motion, locale]);
  return null;
}
