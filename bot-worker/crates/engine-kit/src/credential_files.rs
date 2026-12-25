//! Files that hold credentials and must never be shown or sent.
use tb_js::re;

pub fn is_credential_style_file_name(file_name: &str) -> bool {
    re!(r"(?:^|\.)env(?:\.|$)", "i").test(file_name)
        || re!(r"^id_(?:rsa|ed25519|ecdsa|dsa)(?:_sk)?$", "i").test(file_name)
        || re!(r"\.(?:pem|key|p12|pfx|jks|keystore|keychain(?:-db)?|kdbx)$", "i").test(file_name)
        || re!(r"^\.(?:netrc|npmrc|pypirc|git-credentials|dockercfg|credentials\.(?:json|ya?ml))$", "i").test(file_name)
}

/// These are credential locations, not blanket bans on agent/config folders:
/// generated images and ordinary reports inside those directories remain usable.
/// Both separators are recognized regardless of the host doing the preflight.
fn is_credential_location(path: &str) -> bool {
    re!(r"(?:^|\/)\.codex\/auth\.json$", "i").test(path)
        || re!(r"(?:^|\/)opencode\/auth\.json$", "i").test(path)
        || re!(r"(?:^|\/)weixin-clawbot\/(?:link|inbox|requests)\.json(?:\.|$)", "i").test(path)
        || re!(r"(?:^|\/)\.kimi-code\/(?:config\.toml|credentials\/[^/]+\.json)$", "i").test(path)
        || re!(r"(?:^|\/)\.aws\/(?:credentials|sso\/cache\/[^/]+\.json)$", "i").test(path)
        || re!(r"(?:^|\/)gh\/hosts\.ya?ml$", "i").test(path)
        || re!(r"(?:^|\/)gcloud\/(?:application_default_credentials\.json|credentials\.db|access_tokens\.db)(?:-wal|-shm)?$", "i").test(path)
        || re!(r"(?:^|\/)\.docker\/config\.json$", "i").test(path)
        || re!(
            r"(?:^|\/)(?:chrome|chromium|edge|brave-browser)\/(?:user data\/)?[^/]+\/(?:network\/)?(?:cookies|login data|web data)(?:-wal|-shm|-journal)?$",
            "i"
        )
        .test(path)
        || re!(r"(?:^|\/)(?:firefox|mozilla)\/(?:profiles\/)?[^/]+\/(?:cookies\.sqlite|key[34]\.db|logins\.json)(?:-wal|-shm)?$", "i").test(path)
        || re!(r"(?:^|\/)library\/cookies\/cookies\.binarycookies$", "i").test(path)
}

/// `isCredentialStylePath(path)`; ask once for each path of a file (as given,
/// and resolved).
pub fn is_credential_style_path(file_path: &str) -> bool {
    if file_path.is_empty() {
        return false;
    }
    let normalized = file_path.replace('\\', "/");
    let name = normalized.rsplit('/').next().unwrap_or_default();
    is_credential_style_file_name(name) || is_credential_location(&normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_known_credential_locations() {
        for file in [
            "/home/example/.codex/auth.json",
            r"C:\Users\example\.codex\auth.json",
            "/home/example/.local/share/opencode/auth.json",
            r"C:\Users\example\AppData\Local\opencode\auth.json",
            "/home/example/.claude/.credentials.json",
            "/home/example/.aws/credentials",
            "/home/example/.kimi-code/credentials/kimi-code.json",
            r"C:\Users\example\.kimi-code\credentials\kimi-code.json",
            "/home/example/.kimi-code/config.toml",
            "/private/bot/dsh-home/.credentials.yaml",
            "/private/shared/.credentials.yml",
            "/home/example/.config/gh/hosts.yml",
            "/home/example/.config/gcloud/application_default_credentials.json",
            "/home/example/.netrc",
            "/home/example/.npmrc",
            "/home/example/.git-credentials",
            "/tmp/signing.p12",
            "/tmp/KEYSTORE.JKS",
            "/tmp/signing.pfx",
            "/tmp/id_ecdsa",
            "/home/example/Library/Application Support/Google/Chrome/Default/Network/Cookies",
            "/home/example/Library/Application Support/Google/Chrome/Default/Login Data-wal",
            r"C:\Users\example\AppData\Local\Microsoft\Edge\User Data\Profile 1\Network\Cookies",
            "/home/example/.mozilla/firefox/example.default/cookies.sqlite",
            "/home/example/Library/Keychains/login.keychain-db",
        ] {
            assert!(is_credential_style_path(file), "{file}");
        }
    }

    #[test]
    fn keeps_ordinary_outputs_deliverable() {
        for file in [
            "",
            "/workspace/auth.json",
            "/workspace/hosts.yml",
            "/workspace/credentials-report.md",
            "/home/example/.codex/generated_images/figure.png",
            "/workspace/browser/Cookies.md",
            "/workspace/app/package.json",
            "/home/example/.config/gh/report.md",
            "/workspace/id_ed25519.pub",
            "/home/example/.kimi-code/generated_images/figure.png",
            "/home/example/.kimi-code/credentials/report.md",
            "/workspace/config.toml",
            "/workspace/credentials.yaml",
        ] {
            assert!(!is_credential_style_path(file), "{file}");
        }
    }
}
