//! API Key 存放在本机应用数据目录的 secrets.json（权限 0600，仅当前系统用户可读写）。
//! 之所以不使用 macOS Keychain，是因为开源本地构建采用 ad-hoc 签名，每次重新编译或版本升级都会改变二进制哈希，
//! 导致 macOS 反复弹出「想要使用储存在钥匙串中的机密信息」密码授权框。
use std::collections::HashMap;
use std::path::Path;

fn path(base: &Path) -> std::path::PathBuf {
    base.join("secrets.json")
}

fn load_map(base: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path(base))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_map(base: &Path, map: &HashMap<String, String>) -> anyhow::Result<()> {
    std::fs::create_dir_all(base)?;
    let p = path(base);
    let data = serde_json::to_string_pretty(map)?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&p)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(data.as_bytes())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&p, data)?;
    }
    Ok(())
}

pub fn get(base: &Path, name: &str) -> Option<String> {
    load_map(base).remove(name).filter(|s| !s.trim().is_empty())
}

pub fn set(base: &Path, name: &str, value: &str) -> anyhow::Result<()> {
    let mut map = load_map(base);
    let v = value.trim();
    if v.is_empty() {
        map.remove(name);
    } else {
        map.insert(name.to_string(), v.to_string());
    }
    save_map(base, &map)
}
