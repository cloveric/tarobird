import { contextBridge, ipcRenderer } from 'electron';
import { ISLAND_FROM_PAGE, ISLAND_TO_PAGE, ISLAND_URL } from './island-contract.mjs';

// The island page has no App bridge, Host access, token or network. It draws
// what main sends and reports what the person did.
if (process.isMainFrame && location.href === ISLAND_URL) {
  contextBridge.exposeInMainWorld('tarobirdIsland', {
    receive: listener => { ipcRenderer.on(ISLAND_TO_PAGE, (_event, message) => listener(message)); },
    send: message => ipcRenderer.send(ISLAND_FROM_PAGE, message),
  });
}
