use crate::app::AppState;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{io::Write, path::PathBuf, sync::Mutex, time::Duration};

const NETMEDIC_BUNDLE_ID: &str = "com.wails.NetMedic";
const NETMEDIC_DOWNLOAD_URL: &str = "https://github.com/giornomarino/netmedic/releases/latest";
const NETMEDIC_RELEASE_API: &str =
    "https://api.github.com/repos/giornomarino/netmedic/releases/latest";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetmedicProgress {
    pub installing: bool,
    pub stage: String,
    pub downloaded: u64,
    pub total: u64,
}

static NETMEDIC_INSTALLING: AtomicBool = AtomicBool::new(false);
static NETMEDIC_DOWNLOADED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NETMEDIC_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NETMEDIC_STAGE: Mutex<&'static str> = Mutex::new("");

/// 查询 NetMedic 一键下载安装进度
#[tauri::command]
pub fn netmedic_install_progress() -> NetmedicProgress {
    NetmedicProgress {
        installing: NETMEDIC_INSTALLING.load(Ordering::SeqCst),
        stage: (*NETMEDIC_STAGE.lock().unwrap()).to_string(),
        downloaded: NETMEDIC_DOWNLOADED.load(Ordering::SeqCst),
        total: NETMEDIC_TOTAL.load(Ordering::SeqCst),
    }
}

struct NetmedicInstallGuard;
impl Drop for NetmedicInstallGuard {
    fn drop(&mut self) {
        *NETMEDIC_STAGE.lock().unwrap() = "";
        NETMEDIC_INSTALLING.store(false, Ordering::SeqCst);
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

fn verified_asset(assets: &[GhAsset], tag: &str, name: &str) -> Option<reqwest::Url> {
    let path = format!("/giornomarino/netmedic/releases/download/{tag}/{name}");
    assets
        .iter()
        .filter(|asset| asset.name == name)
        .find_map(|asset| {
            let url = reqwest::Url::parse(&asset.browser_download_url).ok()?;
            (url.scheme() == "https"
                && url.host_str() == Some("github.com")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == path
                && url.query().is_none()
                && url.fragment().is_none())
            .then_some(url)
        })
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    let hex = value.trim().as_bytes();
    if hex.len() != 2 * N {
        return None;
    }
    let mut result = [0; N];
    for (output, pair) in result.iter_mut().zip(hex.chunks_exact(2)) {
        let high = char::from(pair[0]).to_digit(16)?;
        let low = char::from(pair[1]).to_digit(16)?;
        *output = (high * 16 + low) as u8;
    }
    Some(result)
}

fn signature_message(tag: &str, name: &str, digest: &[u8]) -> String {
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("netmedic-release-v1\n{tag}\n{name}\n{hex}\n")
}

fn verification_error() -> String {
    tr!("无法验证 NetMedic 安装包的发布签名。请前往发布页手动安装。",
        "The NetMedic release signature couldn't be verified. You can install manually from the release page.")
}

fn download_error(error: impl std::fmt::Display) -> String {
    tr!(
        "下载 NetMedic 失败：{error}",
        "Failed to download NetMedic: {error}"
    )
}

fn client_for(app: &AppState) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent("ClashForYoung-NetMedicInstaller")
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            let trusted = url.host_str().is_some_and(|host| {
                host == "github.com" || host.ends_with(".githubusercontent.com")
            });
            if trusted
                && url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && attempt.previous().len() < 5
            {
                attempt.follow()
            } else {
                attempt.error("unexpected NetMedic release redirect")
            }
        }));
    if app.connected.load(Ordering::SeqCst) && app.core.is_running() {
        let port = app.settings.lock().unwrap().mixed_port;
        builder = builder.proxy(
            reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).map_err(download_error)?,
        );
    }
    builder.build().map_err(download_error)
}

#[tauri::command]
pub async fn install_netmedic(app: tauri::State<'_, AppState>) -> Result<bool, String> {
    const MAX_BYTES: u64 = 128 * 1024 * 1024;
    let key = option_env!("NETMEDIC_UPDATE_PUBLIC_KEY")
        .and_then(decode_hex::<32>)
        .ok_or_else(verification_error)?;
    let name = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "NetMedic-Windows-amd64-Setup.exe",
        ("macos", _) => "NetMedic-macOS-universal.zip",
        _ => {
            return Err(tr!(
                "当前系统暂不支持一键安装 NetMedic。",
                "One-click NetMedic install isn't supported on this system."
            ))
        }
    };
    if NETMEDIC_INSTALLING.swap(true, Ordering::SeqCst) {
        return Err(tr!(
            "正在下载安装 NetMedic，请稍候。",
            "NetMedic installation is already in progress."
        ));
    }
    let _guard = NetmedicInstallGuard;
    NETMEDIC_DOWNLOADED.store(0, Ordering::SeqCst);
    NETMEDIC_TOTAL.store(0, Ordering::SeqCst);
    *NETMEDIC_STAGE.lock().unwrap() = "checking";

    let client = client_for(&app)?;
    let release: GhRelease = client
        .get(NETMEDIC_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(download_error)?
        .error_for_status()
        .map_err(download_error)?
        .json()
        .await
        .map_err(download_error)?;
    let tag = &release.tag_name;
    if release.draft
        || release.prerelease
        || tag.len() < 2
        || !tag.starts_with('v')
        || !tag[1..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return Err(verification_error());
    }
    let asset = verified_asset(&release.assets, tag, name).ok_or_else(verification_error)?;
    let signature_url = verified_asset(&release.assets, tag, &format!("{name}.sig"))
        .ok_or_else(verification_error)?;
    let mut response = client
        .get(signature_url)
        .send()
        .await
        .map_err(download_error)?
        .error_for_status()
        .map_err(download_error)?;
    let mut signature = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(download_error)? {
        if signature.len() + chunk.len() > 256 {
            return Err(verification_error());
        }
        signature.extend_from_slice(&chunk);
    }
    let signature = std::str::from_utf8(&signature)
        .ok()
        .and_then(decode_hex::<64>)
        .ok_or_else(verification_error)?;
    *NETMEDIC_STAGE.lock().unwrap() = "downloading";

    let mut response = client
        .get(asset)
        .send()
        .await
        .map_err(download_error)?
        .error_for_status()
        .map_err(download_error)?;
    let total = response.content_length().unwrap_or(0);
    if total > MAX_BYTES {
        return Err(verification_error());
    }
    NETMEDIC_TOTAL.store(total, Ordering::SeqCst);
    let work = tempfile::Builder::new()
        .prefix("cfy-netmedic-")
        .tempdir()
        .map_err(download_error)?;
    let installer = work.path().join(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&installer)
        .map_err(download_error)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut downloaded = 0;
    while let Some(chunk) = response.chunk().await.map_err(download_error)? {
        downloaded += chunk.len() as u64;
        if downloaded > MAX_BYTES {
            return Err(verification_error());
        }
        file.write_all(&chunk).map_err(download_error)?;
        hash.update(&chunk);
        NETMEDIC_DOWNLOADED.store(downloaded, Ordering::SeqCst);
    }
    file.flush().map_err(download_error)?;
    drop(file);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(
            signature_message(tag, name, hash.finish().as_ref()).as_bytes(),
            &signature,
        )
        .map_err(|_| verification_error())?;
    *NETMEDIC_STAGE.lock().unwrap() = "installing";
    tauri::async_runtime::spawn_blocking(move || {
        let _work = work;
        install_verified(&installer)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(any(windows, target_os = "macos"))]
fn install_error(error: impl std::fmt::Display) -> String {
    tr!(
        "安装 NetMedic 失败：{error}",
        "Failed to install NetMedic: {error}"
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn installation_lock(dir: &std::path::Path) -> Result<std::fs::File, String> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".netmedic-install.lock"))
        .map_err(install_error)?;
    lock.try_lock().map_err(install_error)?;
    Ok(lock)
}

#[cfg(windows)]
fn install_verified(installer: &std::path::Path) -> Result<bool, String> {
    use std::os::windows::process::CommandExt;
    let local =
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| install_error("LOCALAPPDATA is missing"))?;
    let dir = PathBuf::from(local).join("Programs");
    std::fs::create_dir_all(&dir).map_err(install_error)?;
    let _lock = installation_lock(&dir)?;
    let status = std::process::Command::new(installer)
        .arg("/S")
        .creation_flags(0x0800_0000)
        .status()
        .map_err(install_error)?;
    if !status.success() {
        return Err(install_error(status));
    }
    if !open_netmedic()? {
        return Err(tr!(
            "NetMedic 已安装，但未能启动。",
            "NetMedic was installed, but couldn't be launched."
        ));
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
fn install_verified(archive: &std::path::Path) -> Result<bool, String> {
    let stage_in = |dir: &std::path::Path| {
        tempfile::Builder::new()
            .prefix(".netmedic-")
            .tempdir_in(dir)
    };
    let stage = stage_in(std::path::Path::new("/Applications"))
        .or_else(|_| {
            let home =
                std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("HOME is missing"))?;
            let dir = PathBuf::from(home).join("Applications");
            std::fs::create_dir_all(&dir)?;
            stage_in(&dir)
        })
        .map_err(install_error)?;
    let dir = stage
        .path()
        .parent()
        .ok_or_else(|| install_error("invalid staging directory"))?;
    let _lock = installation_lock(dir)?;
    let result = std::process::Command::new("/usr/bin/ditto")
        .arg("-xk")
        .arg(archive)
        .arg(stage.path())
        .status()
        .map_err(install_error)?;
    let src = stage.path().join("NetMedic.app");
    let target = dir.join("NetMedic.app");
    let backup = stage.path().join("Previous.app");
    if !result.success() || !src.join("Contents/MacOS/NetMedic").is_file() {
        return Err(install_error(
            "the verified archive didn't contain NetMedic.app",
        ));
    }
    let had_previous = target.exists();
    if had_previous {
        std::fs::rename(&target, &backup).map_err(install_error)?;
    }
    if let Err(error) = std::fs::rename(&src, &target) {
        if had_previous && std::fs::rename(&backup, &target).is_err() {
            return Err(install_error(format!(
                "{error}; backup held at {}",
                stage.keep().display()
            )));
        }
        return Err(install_error(error));
    }
    if !std::process::Command::new("/usr/bin/open")
        .arg(&target)
        .status()
        .is_ok_and(|status| status.success())
    {
        if std::fs::rename(&target, &src).is_err()
            || (had_previous && std::fs::rename(&backup, &target).is_err())
        {
            return Err(install_error(format!(
                "launch failed; staging directory held at {}",
                stage.keep().display()
            )));
        }
        return Err(tr!(
            "NetMedic 启动失败，已撤回安装。",
            "NetMedic couldn't launch. The installation was rolled back."
        ));
    }
    Ok(true)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn install_verified(_: &std::path::Path) -> Result<bool, String> {
    Err(verification_error())
}

/// 唤醒本地安装的 NetMedic 进行网络诊断；返回 true 表示已拉起，false 表示未检测到安装
#[tauri::command]
pub fn open_netmedic() -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        for args in [vec!["-b", NETMEDIC_BUNDLE_ID], vec!["-a", "NetMedic"]] {
            if let Ok(st) = std::process::Command::new("open").args(&args).status() {
                if st.success() {
                    return Ok(true);
                }
            }
        }
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let mut cands: Vec<PathBuf> = vec![];
        for key in [
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\App Paths\NetMedic.exe",
            r"HKLM\Software\Microsoft\Windows\CurrentVersion\App Paths\NetMedic.exe",
        ] {
            if let Ok(out) = std::process::Command::new("reg")
                .args(["query", key, "/ve"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    for line in stdout.lines() {
                        for marker in ["REG_SZ", "REG_EXPAND_SZ"] {
                            if let Some((_, val)) = line.split_once(marker) {
                                let trimmed = val.trim().trim_matches('"');
                                if !trimmed.is_empty() {
                                    cands.push(PathBuf::from(trimmed));
                                }
                            }
                        }
                    }
                }
            }
        }
        for var in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Ok(base) = std::env::var(var) {
                cands.push(PathBuf::from(&base).join("NetMedic").join("NetMedic.exe"));
                cands.push(
                    PathBuf::from(&base)
                        .join("Programs")
                        .join("NetMedic")
                        .join("NetMedic.exe"),
                );
            }
        }
        for p in cands {
            if p.is_file() {
                std::process::Command::new(&p)
                    .spawn()
                    .map_err(|e| tr!("无法启动 NetMedic：{e}", "Can't launch NetMedic: {e}"))?;
                return Ok(true);
            }
        }
        if std::process::Command::new("NetMedic.exe").spawn().is_ok() {
            return Ok(true);
        }
        return Ok(false);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        for bin in ["NetMedic", "netmedic"] {
            if std::process::Command::new(bin).spawn().is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// 在系统默认浏览器打开 NetMedic 下载页
#[tauri::command]
pub fn open_netmedic_download() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open")
        .arg(NETMEDIC_DOWNLOAD_URL)
        .status();
    #[cfg(windows)]
    let res = std::process::Command::new("cmd")
        .args(["/C", "start", "", NETMEDIC_DOWNLOAD_URL])
        .status();
    #[cfg(not(any(target_os = "macos", windows)))]
    let res = std::process::Command::new("xdg-open")
        .arg(NETMEDIC_DOWNLOAD_URL)
        .status();

    match res {
        Ok(st) if st.success() => Ok(()),
        Ok(_) => Err(tr!("无法打开浏览器。", "Can't open the browser.")),
        Err(e) => Err(tr!("无法打开浏览器：{e}", "Can't open the browser: {e}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn netmedic_signature_message_and_hex() {
        assert_eq!(
            super::signature_message("v1.2.3", "NetMedic.exe", &[1, 0x2f]),
            "netmedic-release-v1\nv1.2.3\nNetMedic.exe\n012f\n"
        );
        assert_eq!(super::decode_hex::<2>("012F"), Some([1, 0x2f]));
        assert_eq!(super::decode_hex::<2>("01zz"), None);
    }
}
