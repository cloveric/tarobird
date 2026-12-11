import { secureWebPreferences } from './security.mjs';

/** BrowserWindow constructor options for the main TaroBird desktop window. */
export function desktopWindowOptions({ title = 'TaroBird', preload, session, production = false, platform = process.platform, icon }) {
  // Electron's y is the top of the 14px controls, not the legacy Tauri anchor.
  // Centre them at y=28, alongside the 56px sidebar brand row.
  return {
    title,
    width: 1200,
    height: 820,
    minWidth: 600,
    minHeight: 480,
    // Keep Windows/Linux native caption controls; reveal the menu only with Alt.
    autoHideMenuBar: platform === 'win32' || platform === 'linux',
    ...(platform === 'linux' && icon ? { icon } : {}),
    show: false,
    backgroundColor: '#f6f6f6',
    // No acceptFirstMouse on macOS: the click that activates the window stays
    // with AppKit, so it never reaches the page or a paused remote screen.
    ...(platform === 'darwin' ? { titleBarStyle: 'hiddenInset', trafficLightPosition: { x: 18, y: 21 } } : {}),
    webPreferences: { ...secureWebPreferences(preload, session), devTools: !production, backgroundThrottling: false },
  };
}
