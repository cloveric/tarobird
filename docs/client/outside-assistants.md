# 外部助手

让 Grok Bot、ChatGPT、Claude、Muse、Poke，或这台电脑上的 Claude Code、Codex、Cursor，给 TaroBird 里的 Bot 派活、看进度、拿结果。默认关闭。

使用公开的 MCP 协议，其他支持远程 MCP（Streamable HTTP + OAuth）的助手也能接。

## 连接

1. 打开 **设置 → 外部助手**，打开右上角的开关。
2. 点 **连接助手**，选一个，按页面上的话把地址或命令粘贴过去。
3. 助手会打开一个网页，显示 6 位数字。TaroBird 里会同时出现它的请求，数字一致再点 **允许**。手机上也能允许。

数字 10 分钟内有效。关掉请求只是稍后再说，页面上的「等你确认」里还能打开。

有些版本的 Grok Bot 使用 Cursor 的授权页面。此时两边都显示「Grok Bot / Cursor」，允许后会回到 `www.cursor.com`。请确认是你刚刚发起的连接，并核对两边的 6 位数字。

## 用哪个地址

云端的助手要从公网找到这台电脑，四种地址任选一种。电脑上的程序直接用本机地址，不需要公网。

| 地址 | 需要什么 | 重启后 |
| --- | --- | --- |
| 中转 | 已经在用自己的中转 | 不变 |
| 我的域名 | 有一个域名，并且已经转到这台电脑，见下面的[用我的域名](#用我的域名) | 不变 |
| Tailscale | 装好并登录 Tailscale。第一次要在它的网页上允许公网入口（Funnel） | 不变 |
| Cloudflare | 装好 cloudflared，不用账号。新地址有时要等几分钟才生效，页面显示「可用」后再用 | 会变，助手要重新连接 |

- Claude 的网页版和桌面版只能连 443 端口，Muse 还要求是域名，不能是 IP。中转配了域名和 443 端口，就能直接给它们用。不符合时，另开一个 Tailscale 或 Cloudflare 地址，页面会提示。
- Mac 上先用已经装好的 Tailscale 试。页面提示不带公网入口时，再换命令行版。

## 用我的域名

1. 先把域名转到这台电脑，下面两种做法选一种。
2. 在 **设置 → 外部助手 → 连接地址** 里，点「我的域名」旁的 **填写**，填上 `mcp.example.com` 这样的域名。
3. TaroBird 会检查这个网址能不能连到这台电脑。显示「可用」后，就能给 Muse 等助手用。

域名要用 https 和 443 端口，不能是 IP，后面也不能带别的路径。

**做法一：在这台电脑上开 Cloudflare 隧道。** 域名要先放在自己的 Cloudflare 账号里。端口以页面上显示的为准，通常是 6797：

```bash
cloudflared tunnel login
cloudflared tunnel create tarobird
cloudflared tunnel route dns tarobird mcp.example.com
cloudflared tunnel --protocol http2 run --url http://127.0.0.1:6797 tarobird
```

这样只会开放给助手用的地址，不会开放 App 的其他接口。最后一条命令要一直运行。

**做法二：域名指向已经装好中转的服务器。** 证书由服务器上的 nginx 提供，nginx 再转给中转端口（例子里是 8443）：

```nginx
server {
  listen 443 ssl;
  server_name mcp.example.com;
  ssl_certificate     /path/to/fullchain.pem;
  ssl_certificate_key /path/to/privkey.pem;
  client_max_body_size 16m;
  location ~ ^/(mcp|\.well-known/oauth-) {
    proxy_pass https://127.0.0.1:8443;
    proxy_set_header Host $host;
    proxy_http_version 1.1;
    proxy_read_timeout 300s;
  }
}
```

- `Host` 必须是你的域名，TaroBird 按它认地址。
- 防火墙和云厂商的入站规则都要放行 443。
- 服务器在中国大陆时，域名要先完成备案，否则会被云厂商拦截。
- 原来的中转端口不要关，手机和其他电脑还在用它。

## 连接 Muse

1. 在 **连接助手** 里选 **Muse**。已经有带域名、443 端口的地址时，直接看第 2 步。有域名就填上；没有就先开启 Tailscale：第一次点 **去允许**，在 Tailscale 的网页上同意，再回来点 **开启**。
2. 复制页面上的那段话，发给 Muse。
3. 点 Muse 给出的连接按钮。它会打开一个网页，显示 6 位数字。
4. 回到 TaroBird，数字一致就点 **允许**。
5. Muse 问能不能和这个网址共享信息时，也点允许。

连不上时：

- 刚开启的 Tailscale 地址，外面最多要等 10 分钟才能访问。
- 先在浏览器登录 muse.ai，再点连接按钮。
- 还是失败，就把那段话里的 `Name` 换一个，在新对话里重发。

Muse 的自定义连接由 Meta 提供，可用地区以 Meta 为准。

## 能做什么

每个助手单独选一档，再选它能用哪些 Bot。随时可以改，立即生效。

| 档位 | 内容 |
| --- | --- |
| 只读 | 看 Bot、对话、进度、文件改动和额度 |
| 派活 | 再加：开对话、发消息和文件、引导、停止、回答提问、批准权限 |
| 全部 | 可改 Bot 设置（模型、权限等）、建 Bot 和群组，使用 TeamWork、定时任务和终端（需主机开启） |

- 「派活」里的助手可以替你批准 Bot 的权限请求。不想这样，就选「只读」。
- 选「全部」后，助手可以直接修改授权 Bot 的设置，包括模型和权限。终端需先在主机上开启，助手只能通过终端工具操作自己打开的终端。
- 只选了几个 Bot 时，助手只能使用所有成员都获授权的对话，包含群组和话题。创建 Bot 和可转派给其他 Bot 的协作命令需要选「全部 Bot」。

助手开的对话和你自己开的一样，在对话列表里带有它的标志，可以随时接着聊。

## 断开

点开已连接的助手，选 **断开连接**，它马上不能再用。关掉右上角的开关，所有助手都停用；再打开时，之前的助手可以继续用。

## 数据去了哪里

助手读到的对话、文件和结果会交给它自己的服务商，例如 Meta 或 xAI。只给需要的 Bot 和档位。

TaroBird 只记下助手最后一次用的是哪种功能和时间，不记它问了什么。

技术细节见[安全边界](../security-boundaries.md#outside-assistants)。
