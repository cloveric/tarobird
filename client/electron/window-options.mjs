import { secureWebPreferences } from './security.mjs';

/** BrowserWindow constructor options for the main TaroBird desktop window. */
export function desktopWindowOptions({ title = 'TaroBird', preload, session, production = false, platform = process.platform }) {
  // Electron's y is the top of the 14px controls, not the legacy Tauri anchor.
  // Centre them at y=28, alongside the 56px sidebar brand row.
  return {
    title,
    width: 1200,
    height: 820,
    minWidth: 600,
    minHeight: 480,
    // Keep Windows' native caption controls; reveal the menu only with Alt.
    autoHideMenuBar: platform === 'win32',
    show: false,
    backgroundColor: '#f6f6f6',
    // On macOS, acceptFirstMouse delivers activating clicks to the renderer so
    // paused remote-screen sessions deliver the first click on canvas or release
    // control when clicking Stop / local chat. The renderer's macOS first-mouse
    // guard preserves standard macOS safety against accidental click-through.
    ...(platform === 'darwin'
      ? { titleBarStyle: 'hiddenInset', trafficLightPosition: { x: 18, y: 21 }, acceptFirstMouse: true }
      : {}),
    webPreferences: { ...secureWebPreferences(preload, session), devTools: !production, backgroundThrottling: false },
  };
}
