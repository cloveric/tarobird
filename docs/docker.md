# Run a TaroBird Host on a Linux NAS or VPS

[简体中文](docker.zh-CN.md)

Run the headless Host and web client from the official image with Docker Engine and Compose v2 on Linux x86-64 or ARM64. Use the phone App or a browser to manage Bots. This setup does not provide desktop windows, the system tray or screen control of the server.

## Start the Host

```sh
mkdir tarobird && cd tarobird
curl -fsSLO https://raw.githubusercontent.com/cloveric/tarobird/main/compose.yaml
docker compose pull
docker compose up -d --wait
docker compose exec tarobird tarobird status
```

On first start the container creates its identity, chooses available ports and enrolls the management CLI. Set `TAROBIRD_HOST_NAME` before the first start to override the default name TaroBird. Recreating a container keeps the existing name.

Compose uses [host networking](https://docs.docker.com/engine/network/drivers/host/) so the Host can select the server's real interfaces for pairing. There are no port mappings. Only use this on a trusted machine. Engines can also reach services on the server's loopback interface. Keep the Docker socket and your personal home directory out of the container.

## Choose an image version

Images are published at `ghcr.io/cloveric/tarobird` for `linux/amd64` and `linux/arm64`, starting with 1.16.1. Docker picks the right one for the server.

| Tag | Contents |
| --- | --- |
| `latest` | The newest stable release. Compose uses this by default |
| `1.16.1` | Exactly that release |

To stay on one release, put the version in a file named `.env` next to `compose.yaml`. All `docker compose` commands in that folder then use it.

```sh
echo TAROBIRD_VERSION=1.16.1 >> .env
```

## Set up an AI engine

Install and authenticate at least one Linux CLI inside the container. For example, for Codex run the following commands.

```sh
docker compose exec tarobird npm install -g @openai/codex
docker compose exec tarobird codex login --device-auth
docker compose exec tarobird tarobird engines status
```

Choose an engine that supports the server's architecture. npm installs global tools under `/home/node/.local`. A detected executable still needs its own login. The container does not inherit the server's AI accounts or files. To share an existing project for reading, add a read-only bind mount for just that folder and select the container path in the conversation.

## Pair a phone

Run the first command on the server. Scan the terminal QR code or paste the full connection details into the App. Verify the Host and device, then replace `CODE` with the eight digits displayed on the phone. After approval, create a Bot from the App.

```sh
docker compose exec tarobird tarobird pair --lan
docker compose exec tarobird tarobird devices approve CODE
```

- On a NAS with multiple interfaces, append `--address LAN_IP` to the first command, using the NAS address reachable from the phone. Allow the trusted LAN to reach the HTTPS port in the invitation. Enabling a new listener may restart the internal service while the container stays up.
- On a remote VPS, one option is to join the phone and server to the same Tailscale network and replace `--lan` with `--tailscale`. See [Host CLI](host-cli.md) for other routes.

## Pair a browser

```sh
docker compose exec tarobird tarobird pair --browser
```

The default link uses loopback. To open it on another computer, run an SSH tunnel on that computer. Replace both occurrences of `PORT` with the same port from the link and supply your SSH destination.

```sh
ssh -N -L 127.0.0.1:PORT:127.0.0.1:PORT user@nas.example
```

Keep the tunnel open, follow the original link, choose **Pair this device** and approve the code on the server as above. Keep invitations, QR codes and approval codes private. Do not expose the local HTTP port to the internet. See the [web client guide](client/web-client.md) for trusted HTTPS access.

## Verify a real reply and saved data

The health check tests the Host. To check an engine as well, use a paired browser or phone to create a Bot with a model available to your account. Start a conversation and ask it to calculate a small sum. Check for the answer in the Bot's reply. If a provider reports that the model is unavailable, check the engine's login and try another available model.

For example, you can install OpenCode in the running container and list the models offered by its built-in provider. Availability and any charges depend on the provider.

```sh
docker compose exec tarobird npm install -g opencode-ai
docker compose exec tarobird opencode models opencode
```

On a test deployment, wait for all tasks to finish, then run `docker compose up -d --force-recreate --wait` from the same folder with the same Compose project name. Reopen the original link to the Host in the paired browser profile, without generating another invitation. Verify that the Bot and the answer are still there. A new project name creates a separate volume.

## Upgrade and recover

The default Compose project `tarobird` uses a named volume `tarobird_home` for all of `/home/node`, including the Host identity, paired devices, chats, Bot workspaces and engine credentials. The service runs as UID 1000. Keep the same project name and local volume and run only one container per home.

Wait for long tasks to finish, run `docker compose stop` and back up the entire [volume](https://docs.docker.com/engine/storage/volumes/). Protect backups like credentials. If `.env` names a version, change it to the new one. Then run these commands from the same folder.

```sh
docker compose pull
docker compose up -d --wait
```

If the download fails, start the previous container with `docker compose start`. **Avoid `docker compose down -v` as it deletes the volume.**

To go back, run `docker compose stop`, restore the backup you made before the upgrade, set `TAROBIRD_VERSION` in `.env` to the earlier version and run the two commands again. Do not start an earlier version on data that a newer one has already used.

If you built the image from source until now, run `git pull --ff-only` in that checkout first, then the two commands above. The volume stays the same.

- Let Compose manage starts, stops and upgrades. The Host drains active work on shutdown. Docker can force termination after the six-minute grace period.
- Check `docker compose ps`, `docker compose logs --tail 50 tarobird` and, while running, `docker compose exec tarobird tarobird logs`. A failed health probe alone does not interrupt work. Check port conflicts, resources and active tasks before using `docker compose restart`.
- Restore the full backup if an existing Host is missing its identity, database or configuration. For CLI enrollment problems, run `tarobird enroll` inside the container.

## Build from source instead

This needs BuildKit. `TAROBIRD_IMAGE` keeps your build apart from the official image.

```sh
git clone https://github.com/cloveric/tarobird.git
cd tarobird
echo TAROBIRD_IMAGE=tarobird:local >> .env
docker compose up -d --build --wait
```

After building, run `node tests/docker-host-smoke.mjs tarobird:local` from the checkout to test the image. It uses disposable containers without network access, verifies restart and identity protection, then removes its own test volume.
