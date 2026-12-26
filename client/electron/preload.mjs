import { contextBridge, ipcRenderer, webUtils } from 'electron';
import { BRIDGE_VERSION, SCREEN_PORT, APP_ORIGIN, NATIVE_REQUEST, NATIVE_BOOTSTRAP, NATIVE_EVENT, DESKTOP_EVENT, DESKTOP_EVENTS, DESKTOP_COMMANDS, DESKTOP_MEMORY_PRESSURE, VIEW_COMMANDS, NATIVE_PLUGIN_INSTALL, PLUGIN_APPEARANCE, PLUGIN_HOST_KINDS, PLUGIN_HOST_READY, PLUGIN_HOST_REPLY, PLUGIN_HOST_REQUEST, isEntryURL, isObject } from './contract.mjs';
import { installExternalLinks } from './external-links.mjs';
import { publishPluginAppearance } from './plugin-appearance.mjs';

// Built as one CJS file for a sandboxed preload. Never expose ipcRenderer,
// Electron event objects, require, filesystem paths or child process handles.
if (process.isMainFrame && isEntryURL(location.href)) {
  let sequence = 0;
  // Captured once per preload document and kept in its isolated world. An old
  // page cannot renew this capability while its navigation is being committed.
  let token;
  const subscriptions = new Map();
  const socketSubscriptions = new Map();
  const desktopListeners = new Map();
  let retired = false;
  addEventListener('pagehide', () => { retired = true; subscriptions.clear(); socketSubscriptions.clear(); desktopListeners.clear(); }, { once: true });
  ipcRenderer.on(SCREEN_PORT, (event, value) => {
    if (retired || !isObject(value) || typeof value.channelId !== 'string' || typeof value.sessionId !== 'string' || event.ports.length !== 1) { for (const port of event.ports) port.close(); return; }
    window.postMessage({ type: SCREEN_PORT, ...value }, APP_ORIGIN, event.ports);
  });
  ipcRenderer.on(DESKTOP_EVENT, (_event, event) => {
    if (retired || !isObject(event) || !DESKTOP_EVENTS.includes(event.name)) return;
    for (const receive of desktopListeners.get(event.name) ?? []) { try { receive(event.payload); } catch { /* independent consumers */ } }
  });
  ipcRenderer.on(NATIVE_EVENT, (_event, event) => {
    if (!isObject(event) || !isObject(event.payload)) return;
    const subscription = subscriptions.get(event.subscription);
    if (!subscription) return;
    if (event.payload.kind === 'close') {
      subscriptions.delete(event.subscription); socketSubscriptions.delete(subscription.id);
    }
    try { subscription.receive(event.payload); } catch { /* consumer failure cannot break other sockets */ }
  });
  const bootstrap = async () => {
    for (let attempt = 0; ; attempt++) {
      if (retired) throw new Error('native_document_retired');
      try {
        const value = await ipcRenderer.invoke(NATIVE_BOOTSTRAP);
        if (retired) throw new Error('native_document_retired');
        return value;
      } catch (error) {
        if (retired || attempt >= 4 || !String(error).includes('native_document_not_committed')) throw error;
        await new Promise(resolve => setTimeout(resolve, 50));
      }
    }
  };
  const send = async request => {
    if (retired) throw new Error('native_document_retired');
    if (!token) {
      const pending = bootstrap(); token = pending;
      void pending.catch(() => { if (token === pending) token = undefined; });
    }
    const response = await ipcRenderer.invoke(NATIVE_REQUEST, { ...request, token: await token });
    if (!isObject(response) || typeof response.ok !== 'boolean') throw new Error('invalid_native_response');
    if (!response.ok) throw new Error(typeof response.error === 'string' ? response.error : 'native_request_failed');
    return response.result;
  };
  installExternalLinks(addEventListener, url => send({ command: 'desktop_open_url', args: { url } }));
  publishPluginAppearance(value => { if (!retired) ipcRenderer.send(PLUGIN_APPEARANCE, value); });
  let pluginHost;
  ipcRenderer.on(PLUGIN_HOST_REQUEST, (_event, request) => {
    if (!retired && pluginHost && isObject(request) && typeof request.id === 'string' && PLUGIN_HOST_KINDS.includes(request.kind)) pluginHost(request);
  });
  contextBridge.exposeInMainWorld('tarobotDesktop', {
    version: BRIDGE_VERSION, engine: 'electron', platform: process.platform,
    isMemoryPressure: async () => await send({ command: DESKTOP_MEMORY_PRESSURE, args: {} }) === true && !retired,
    on: (name, receive) => {
      if (retired || !DESKTOP_EVENTS.includes(name) || typeof receive !== 'function') throw new Error('invalid_desktop_listener');
      const listeners = desktopListeners.get(name) ?? new Set();
      if (listeners.size >= 256) throw new Error('desktop_listener_limit');
      listeners.add(receive); desktopListeners.set(name, listeners);
      return () => { listeners.delete(receive); };
    },
    invoke: async (command, args = {}) => {
      if (![...VIEW_COMMANDS, ...DESKTOP_COMMANDS].includes(command) || command === 'net_socket_open'
        || command === DESKTOP_MEMORY_PRESSURE || command === NATIVE_PLUGIN_INSTALL || !isObject(args)) throw new Error('unknown_native_command');
      if ((command === 'desktop_project_login' || (command === 'desktop_project_star' && args.login)) && !globalThis.navigator?.userActivation?.isActive) throw new Error('user_gesture_required');
      if (command === 'net_document') { subscriptions.clear(); socketSubscriptions.clear(); }
      if (command === 'net_cancel') {
        subscriptions.delete(socketSubscriptions.get(args.id)); socketSubscriptions.delete(args.id);
      }
      return send({ command, args });
    },
    // The page passes the picked File itself; its path stays on this side.
    installNativePlugin: async file => {
      const path = webUtils.getPathForFile(file);
      if (!path) throw new Error('native_plugin_unreadable');
      return send({ command: NATIVE_PLUGIN_INSTALL, args: { path } });
    },
    hostPlugins: receive => {
      if (retired || pluginHost || typeof receive !== 'function') throw new Error('invalid_plugin_host');
      pluginHost = receive;
      ipcRenderer.send(PLUGIN_HOST_READY, true);
      return () => {
        if (pluginHost !== receive) return;
        pluginHost = undefined;
        ipcRenderer.send(PLUGIN_HOST_READY, false);
      };
    },
    answerPlugin: (id, response) => {
      if (!retired && typeof id === 'string' && isObject(response)) ipcRenderer.send(PLUGIN_HOST_REPLY, id, response);
    },
    openSocket: async (args, receive) => {
      if (!isObject(args) || typeof args.id !== 'string' || typeof receive !== 'function' || socketSubscriptions.has(args.id)
        || subscriptions.size >= 64) throw new Error('invalid_native_subscription');
      const subscription = ++sequence;
      subscriptions.set(subscription, { id: args.id, receive }); socketSubscriptions.set(args.id, subscription);
      try { return await send({ command: 'net_socket_open', args, subscription }); }
      catch (error) { subscriptions.delete(subscription); socketSubscriptions.delete(args.id); throw error; }
    },
  });
}
