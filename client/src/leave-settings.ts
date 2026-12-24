/** Sent on `window` before a conversation opens from the menu bar, the tray or
 * the island. `detail` opens it. An open Settings page takes the event, asks
 * about unsaved changes when there are any, closes and then runs it. */
export const LEAVE_SETTINGS_EVENT = "tarobird-leave-settings";
