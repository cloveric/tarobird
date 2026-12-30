import { t } from "./i18n.js";

export function updateErrorMessage(error: string) {
  switch (error) {
    case "design_not_saved": return t("设计尚未保存，更新尚未开始。请保留设计页面并重试保存。");
    case "linux_update_notice_only": return t("Linux 版暂不支持应用内自动替换安装，请前往发布页下载更新。");
    case "github_update_login_required": return t("GitHub 登录已失效，请重新登录后检查更新。");
    case "github_update_denied": return t("已拒绝 GitHub 登录，可重新尝试。");
    case "github_update_expired": return t("GitHub 验证码已过期，请重新登录。");
    case "github_update_network": return t("无法连接 GitHub，请检查网络后重试。");
    case "github_update_configuration": return t("此版本的 GitHub 更新配置不完整，请联系发布者。");
    case "github_update_repo_unavailable": return t("当前 GitHub 账号无法读取更新仓库，请确认账号有访问权限。");
    case "github_update_signature": return t("更新签名验证失败，未安装更新。请重试或联系发布者。");
    case "github_update_invalid_offer": return t("此更新已失效，请重新检查更新。");
    case "github_update_redownload_required": return t("已下载的更新文件已失效，请重新检查并下载更新。");
    case "github_update_cancelled": return t("GitHub 更新操作已取消，请重试。");
    case "github_update_browser": return t("未能打开浏览器，请点击“打开 GitHub 验证页面”重试。");
    case "github_update_response": case "github_update_manifest": case "github_update_bounds": return t("GitHub 更新信息无效，请稍后重试或联系发布者。");
    case "github_update_keychain": return t("无法访问系统安全凭据存储，请检查系统权限后重试。");
    case "github_update_installed_host_failed": return t("应用文件已更新，但本机主机恢复尚未确认。请重新启动 TaroBird，原有数据和恢复备份已保留。");
    case "github_update_host": return t("本机任务尚未完成或主机恢复未确认，请检查任务状态后重试。原有数据已保留。");
    case "github_update_permissions": return t("无法写入应用所在目录，请将 TaroBird 安装到你有写入权限的位置后重试。");
    case "github_update_recovery": return t("更新恢复未完成，旧版应用备份已保留。请联系支持，不要清理应用数据。");
    case "github_update_install": return t("未能完成更新安装，请重试。");
    case "github_update_busy": return t("更新程序仍在忙，请稍后再试。");
    case "github_update_failed": return t("GitHub 更新操作失败，请重试。");
    default: return error;
  }
}
