# Build a community side panel

Use Node 24 and an installed checkout. From the repository root run

```sh
npm run build
node scripts/pack-local-plugin.mjs pack --manifest docs/client/community-counter/manifest.json --bundle docs/client/community-counter/index.html --out counter.tarobird-plugin
```

On macOS or Windows Electron, open Plugin Marketplace → Discover → Allow
third-party plugins. Read the warning, enable, choose Install from file and
review the exact package. Select only the permissions you need. Click Open
under Installed. The example counts without grants. Allow device storage
to keep the count. Copy and Export need permission and a fresh App prompt.
Use Installed → Manage permissions or reimport the identical package to
change grants. Saving closes the panel. Cancel keeps the existing grants.
Reimport if the installed copy fails verification. Changed files need a higher
version with the same ID, repository and author. Updates close existing panels.
Switching off preserves data and stops community tools. Choose Open to run again.

Start from [manifest.json](community-counter/manifest.json) and
[index.html](community-counter/index.html). Replace the example source and
author with your own. Use a unique lowercase `community.*` ID, an
`owner/repository` source, commit, attribution, numeric x.y.z version,
`official: false`, desktop only and one side panel. The packer fills in UTF-8
size and SHA-256. Limits are 2 MiB of HTML and 4 MiB packaged. Use inline
scripts/styles. Direct network, frames, workers, JavaScript eval, native
programs, credentials, chat history and canvas are unsupported. Unsupported
manifest capabilities reject the package.

Send `{ protocol: "tarobird.plugin.v1", id, method, ...fields }` to
`parent.postMessage(message, "*")`. Use a fresh request ID up to 64 characters.
Check the reply's source, protocol, ID, `ok` and `result` or `error`.
`host.hello` lists actual grants. Handle denial. Supported calls include

- `theme.read` permits `theme.get`. `storage.device` permits `storage.get`,
  `storage.set`, `storage.remove`, `storage.list`, `storage.clear` (string
  keys and values, 64 keys and 512 KiB per plugin).
- `clipboard.write` takes `text`. `files.export` permits `workspace.export`
  with `filename` and `content`.
- `runtime.wasm` allows the WebAssembly API in the sandbox. Include module
  bytes inline. This permission does not grant network or native access.
- `bot.bridge` enables `bot.targets.list` for eligible conversations on the
  current Host. It exposes titles and Bot identities. To request a task use
  `bot.turn.send` with `conversationId`, `botId` and `prompt`. Each send
  needs separate App confirmation of the target, entire request and any
  attachments. Use the returned `turnId` with `bot.turn.poll` for this
  panel's own replies. `bot.turn.cancel` stops local tracking only. A Bot
  may still finish accepted work. A plugin with network access can forward
  titles and replies to approved sites.
- Add `network.domains` and up to 12 exact lowercase public DNS names in
  `domains`, e.g. `["api.example.org"]`. Each name needs explicit approval.
  Use `network.fetch` with `url` for HTTPS GET, optionally `body` for a text
  POST. The result contains `status` and `text`. Use `network.socket.open`
  with `url` (WSS) and `socket` (a short alphanumeric name), then
  `network.socket.send` with `socket` and `text`, `network.socket.read` with
  `socket` (text or null if empty), and `network.socket.close` with `socket`.
  Only port 443, no redirects, cookies or custom headers. Requests time out
  after 15 seconds. Responses are capped at 1 MiB. Sockets last up to five
  minutes. Background panels lose their connections.

The sandbox is no substitute for a firewall. Install only files you trust.
Source labels are unverified. Approved sites can receive data from the plugin.
