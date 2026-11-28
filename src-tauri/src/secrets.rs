//! API Key 存放在 macOS 钥匙串 / Windows 凭据管理器，不落盘明文。
const SERVICE: &str = "dev.tingji.app";

pub fn get(name: &str) -> Option<String> {
    keyring::Entry::new(SERVICE, name)
        .ok()?
        .get_password()
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn set(name: &str, value: &str) -> anyhow::Result<()> {
    let entry = keyring::Entry::new(SERVICE, name)?;
    if value.is_empty() {
        let _ = entry.delete_credential();
    } else {
        entry.set_password(value)?;
    }
    Ok(())
}
