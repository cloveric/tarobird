# Update all computers

[中文](update-computers.zh-CN.md) · [日本語](update-computers.ja.md) · [Back to README](../../README.md)

When you use TaroBird on several computers, one of them, or your phone, can start the update on all of them.

## Update all

1. When a new version is out, the App on Mac and Windows shows a card. Press **Update all**, or **Only this one** to update just the computer in front of you.
2. You can also open **Settings → General → App updates**. On a phone it is in the same place. The list shows every computer, its version and how far it is.

What happens then:

- Every computer downloads the official version from GitHub itself and checks its signature. The device you press on sends only "please update": no file, no address and no version.
- Only your own approved devices can ask for it. Outside assistants and members cannot.
- A computer with running tasks waits until they finish, then restarts once. **Skip** leaves it as it is; **Stop** ends the update on all computers that have not begun to install.
- The computer you are using updates last.
- Computers that are offline are left out. Press **Update all** again when they are back.
- Chats, Bots and paired devices are kept.

## Before the first time

A computer must already have a version with this feature. Until then its row says that it has to be updated by hand once: open TaroBird on that computer and use **Settings → General → App updates** there.

"Open TaroBird on that computer first" means that its Bots are running but the App is closed and could not be opened from here. Open the App there; the update then goes on by itself.

## Computers you update by hand

| Computer | How to update |
|---|---|
| Server with the TaroBird CLI | Install the new package next to the old one, then `tarobot update stage` and `tarobot update apply`. [Steps](../host-cli-update.md#rust-bot-worker) |
| Docker | `docker compose pull`, then `docker compose up -d --wait`. [Steps](../docker.md#upgrade-and-recover) |
| Linux desktop App | Download the new package from the [release page](https://github.com/cloveric/tarobird/releases/latest) and replace the old one. [Linux guide](../linux-desktop.md) |
| Phone or tablet | From the App Store or Google Play. |

## For developers

The Host keeps one request in memory and passes it to the App on the same computer (`src/hub/app-update.ts`, `GET`/`POST /api/app-update`, frame `app-update.updated`). That App runs its normal updater (`client/src/app-update-agent.ts`). The list and the order are in `client/src/update-fleet.ts`. A request ends when the App reports it finished, when it is cancelled, when the Host restarts, or after 24 hours. The App remembers the request it installed for, so a failed installation is reported and never repeated in a loop.
