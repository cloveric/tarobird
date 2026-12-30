# 更新所有电脑

[English](update-computers.md) · [日本語](update-computers.ja.md) · [返回 README](../../README.zh-CN.md)

在多台电脑上使用 TaroBird 时，用其中一台或手机点一次，就能让所有电脑一起更新。

## 全部更新

1. 有新版本时，Mac 和 Windows 上的 App 会弹出卡片。点**全部更新**；只想更新眼前这台，点**只更新这台**。
2. 也可以打开**设置 → 通用 → 应用更新**，手机上在同一个位置。列表里有每台电脑的版本和更新进度。

点了之后：

- 每台电脑自己从 GitHub 下载官方版本，并核对签名。你点的那台设备只发出「请更新」，不传安装包、网址或版本号。
- 只有你自己批准过的设备能发出请求，外部助手和其他成员不能。
- 有任务在跑的电脑会等任务做完，再重启一次。**跳过**表示这台不更新；**停止**会让还没开始安装的电脑都不再更新。
- 你正在用的这台最后更新。
- 离线的电脑这次不更新，等它上线后再点一次**全部更新**。
- 聊天记录、Bot 和配对都会保留。

## 第一次使用之前

每台电脑都要先装上带有这个功能的版本。在那之前，列表会提示它要先手动更新一次：在那台电脑上打开 TaroBird，到**设置 → 通用 → 应用更新**里更新。

「先打开那台电脑上的 TaroBird」表示：那台电脑的 Bot 在运行，但 App 关着，从这里也没能打开。到那台电脑上打开 App，更新会自动继续。

## 需要手动更新的电脑

| 电脑 | 怎么更新 |
|---|---|
| 用 TaroBird CLI 的服务器 | 把新版本装到另一个目录，再运行 `tarobot update stage` 和 `tarobot update apply`。[步骤](../host-cli-update.md#rust-bot-worker) |
| Docker | `docker compose pull`，再运行 `docker compose up -d --wait`。[步骤](../docker.zh-CN.md) |
| Linux 桌面 App | 从[发布页](https://github.com/cloveric/tarobird/releases/latest)下载新版本，替换旧的。[Linux 说明](../linux-desktop.zh-CN.md) |
| 手机和平板 | 在 App Store 或 Google Play 更新。 |
