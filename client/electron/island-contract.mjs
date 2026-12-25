// Shared by main, the sandboxed island preload and its page; no imports, so the
// preload bundle never pulls Node modules into the sandbox.
export const ISLAND_ORIGIN = 'tarobot-island://island';
export const ISLAND_URL = `${ISLAND_ORIGIN}/island.html`;
export const ISLAND_TO_PAGE = 'tarobot-island:to-page:v1';
export const ISLAND_FROM_PAGE = 'tarobot-island:from-page:v1';
export const ISLAND_CSP = "default-src 'none'; script-src 'self'; style-src 'self'; img-src data:; base-uri 'none'; form-action 'none'";
/** Points, not pixels. The window is larger than anything it draws, so the
 * light can fall off softly; everything outside the shape is click-through. */
export const ISLAND_WIDTH = 960;
export const ISLAND_HEIGHT = 620;
