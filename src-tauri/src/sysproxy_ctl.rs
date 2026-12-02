//! 系统代理：连接时指向本软件，断开或退出时恢复原样。
//! 原来的设置存在 sysproxy-backup.json，软件崩溃后下次启动也能恢复。

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use sysproxy::Sysproxy;

const HOST: &str = "127.0.0.1";

#[cfg(target_os = "windows")]
const BYPASS: &str = "localhost;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;<local>";
#[cfg(not(target_os = "windows"))]
const BYPASS: &str = "127.0.0.1,192.168.0.0/16,10.0.0.0/8,172.16.0.0/12,localhost,*.local,timestamp.apple.com";

#[derive(Serialize, Deserialize, Default)]
struct Backup {
    enable: bool,
    host: String,
    port: u16,
    bypass: String,
}

fn backup_path(dir: &Path) -> PathBuf {
    dir.join("sysproxy-backup.json")
}

fn is_ours(p: &Sysproxy, port: u16) -> bool {
    p.enable && p.port == port && (p.host == HOST || p.host == "localhost")
}

pub fn enable(dir: &Path, port: u16) -> Result<(), String> {
    let cur = Sysproxy::get_system_proxy()
        .map_err(|e| crate::tr!("无法读取当前系统代理：{e}", "Can't read the current system proxy: {e}"))?;
    if is_ours(&cur, port) {
        return Ok(());
    }
    let backup = Backup { enable: cur.enable, host: cur.host, port: cur.port, bypass: cur.bypass };
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(backup_error)?;
    serde_json::to_writer(&mut file, &backup).map_err(backup_error)?;
    file.flush().map_err(backup_error)?;
    file.as_file().sync_all().map_err(backup_error)?;
    file.persist(backup_path(dir)).map_err(backup_error)?;
    let proxy = Sysproxy { enable: true, host: HOST.into(), port, bypass: BYPASS.into() };
    proxy.set_system_proxy().map_err(|e| crate::tr!("设置系统代理失败：{e}", "Failed to set the system proxy: {e}"))
}

fn backup_error(e: impl std::fmt::Display) -> String {
    crate::tr!("无法保存系统代理备份：{e}", "Can't save the system proxy backup: {e}")
}

/// 备份里的代理现在能不能连上（只检查本机地址；远程代理无法可靠判断，照常还原）
fn alive(host: &str, port: u16) -> bool {
    let local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0");
    if !local {
        return true;
    }
    let ip = if host == "::1" { std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST) } else {
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    };
    let addr = std::net::SocketAddr::new(ip, port);
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).is_ok()
}

/// 恢复连接前的系统代理设置；没有备份就直接关闭
pub fn disable(dir: &Path, port: u16) -> Result<(), String> {
    let cur = Sysproxy::get_system_proxy()
        .map_err(|e| crate::tr!("无法读取当前系统代理：{e}", "Can't read the current system proxy: {e}"))?;
    if !is_ours(&cur, port) {
        clear_backup(dir)?;
        return Ok(());
    }
    let backup = match std::fs::read_to_string(backup_path(dir)) {
        Ok(text) => Some(serde_json::from_str::<Backup>(&text)
            .map_err(|e| crate::tr!("系统代理备份无法读取：{e}", "Can't read the system proxy backup: {e}"))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(crate::tr!("系统代理备份无法读取：{e}", "Can't read the system proxy backup: {e}")),
    };
    let restore = match backup {
        // 原来就开着别的代理（而且不是我们自己），并且它现在还活着：还原它。
        // 如果那个代理已经退出（比如之前开着 Clash for Young / Clash Verge，后来关掉了），
        // 还原过去就会让整台电脑断网，所以改成直接关闭系统代理。
        Some(b) if b.enable && !(b.port == port && matches!(b.host.as_str(), HOST | "localhost")) && alive(&b.host, b.port) => {
            Sysproxy { enable: true, host: b.host, port: b.port, bypass: b.bypass }
        }
        Some(b) => {
            let bypass = if b.bypass.is_empty() { BYPASS.to_string() } else { b.bypass };
            let host = if b.host.is_empty() { HOST.to_string() } else { b.host };
            Sysproxy { enable: false, host, port: if b.port == 0 { port } else { b.port }, bypass }
        }
        None => Sysproxy { enable: false, host: HOST.into(), port, bypass: BYPASS.into() },
    };
    restore.set_system_proxy()
        .map_err(|e| crate::tr!("恢复系统代理失败：{e}", "Failed to restore the system proxy: {e}"))?;
    clear_backup(dir)
}

fn clear_backup(dir: &Path) -> Result<(), String> {
    match std::fs::remove_file(backup_path(dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(crate::tr!("无法清理已恢复的系统代理备份：{e}", "Can't remove the restored system proxy backup: {e}")),
    }
}

/// 启动时恢复上次异常退出留下的设置，也兼容未写备份的旧版。
pub fn recover_on_startup(dir: &Path, port: u16) -> Result<(), String> {
    disable(dir, port)
}
