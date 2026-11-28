//! 自动更新：检查 GitHub Release、下载 MSI、校验 SHA256 并交给 msiexec。

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{PCWSTR, w};

use crate::ui::kit::text::wide;
use crate::util::error::{AppError, Result};

/// 更新检查完成消息（携带全局 PENDING 里的 UpdateInfo）。
pub const WM_APP_UPDATE_FOUND: u32 = WM_APP + 23;
const API_HOST: &str = "api.github.com";
const API_PATH: &str = "/repos/HaroldLoui/windows-cap/releases/latest";
const CHECK_INTERVAL_SECONDS: u64 = 24 * 60 * 60;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static PENDING_UPDATE: Mutex<Option<UpdateInfo>> = Mutex::new(None);

/// 可安装的更新。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub html_url: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub size: u64,
}

#[derive(Deserialize)]
struct ReleaseJson {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<AssetJson>,
}

#[derive(Deserialize)]
struct AssetJson {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

/// 检查最新稳定版；没有更新或没有 MSI 资产时返回 None。
pub fn check() -> Result<Option<UpdateInfo>> {
    let body = http_get(API_HOST, API_PATH)?;
    let release: ReleaseJson = serde_json::from_slice(&body)
        .map_err(|error| AppError::msg(format!("解析更新信息失败: {error}")))?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let Some(latest) = parse_version(&release.tag_name) else {
        return Ok(None);
    };
    let current = parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0));
    if latest <= current {
        return Ok(None);
    }

    let Some(asset) = release
        .assets
        .iter()
        .find(|asset| asset.name.to_ascii_lowercase().ends_with(".msi"))
    else {
        log::warn!("最新版本 {} 没有 MSI 资产，跳过自动更新", release.tag_name);
        return Ok(None);
    };

    Ok(Some(UpdateInfo {
        version: release.tag_name.trim_start_matches('v').to_string(),
        html_url: release.html_url,
        download_url: asset.browser_download_url.clone(),
        sha256: asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .map(str::to_string),
        size: asset.size,
    }))
}

/// 下载并校验 MSI；返回临时文件路径。
pub fn download(info: &UpdateInfo) -> Result<PathBuf> {
    let (host, path) = split_url(&info.download_url)?;
    if host != "github.com" && !host.ends_with(".githubusercontent.com") {
        return Err(AppError::msg(format!("不信任的下载域名: {host}")));
    }
    let bytes = http_get(host, &path)?;
    if info.size > 0 && bytes.len() as u64 != info.size {
        return Err(AppError::msg(format!(
            "更新包大小不符: 期望 {}，实际 {}",
            info.size,
            bytes.len()
        )));
    }
    if let Some(expected) = &info.sha256 {
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(AppError::msg(format!(
                "更新包 SHA256 校验失败: 期望 {expected}，实际 {actual}"
            )));
        }
    }

    let target = std::env::temp_dir().join(format!("window-cap-update-{}.msi", info.version));
    std::fs::write(&target, &bytes)?;
    Ok(target)
}

/// 启动 msiexec，等待当前进程退出后安装并重启已安装副本。
pub fn install(msi: &Path) -> Result<()> {
    let restart = installed_exe().ok_or_else(|| AppError::msg("找不到安装目录"))?;
    let command = format!(
        "ping -n 3 127.0.0.1 >nul & msiexec /i \"{}\" /passive /norestart & start \"\" \"{}\"",
        msi.display(),
        restart.display()
    );
    Command::new("cmd")
        .arg("/C")
        .raw_arg(&command)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

/// 常驻启动时在后台检查更新；`force` 跳过每日一次的限制。
pub fn spawn_check(hwnd: HWND, force: bool) {
    let window = hwnd.0 as isize;
    std::thread::spawn(move || {
        if !force && !should_check() {
            return;
        }
        std::thread::sleep(Duration::from_secs(3));
        match check() {
            Ok(Some(info)) => {
                if let Ok(mut pending) = PENDING_UPDATE.lock() {
                    *pending = Some(info);
                }
                mark_checked();
                // SAFETY: 窗口销毁后 PostMessageW 只返回错误。
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(window as *mut c_void)),
                        WM_APP_UPDATE_FOUND,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            Ok(None) => {
                mark_checked();
                log::info!("update check: 已是最新版本");
            }
            Err(error) => log::warn!("update check failed: {error}"),
        }
    });
}

/// 取出后台检查得到的更新。
pub fn take_pending() -> Option<UpdateInfo> {
    PENDING_UPDATE
        .lock()
        .ok()
        .and_then(|mut pending| pending.take())
}

fn installed_exe() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|path| {
        PathBuf::from(path)
            .join("Programs")
            .join("window-cap")
            .join("window-cap.exe")
    })
}

fn state_file() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|path| {
        PathBuf::from(path)
            .join("window-cap")
            .join("update-check.txt")
    })
}

fn should_check() -> bool {
    let Some(path) = state_file() else {
        return true;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return true;
    };
    let Ok(last) = text.trim().parse::<u64>() else {
        return true;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    now.saturating_sub(last) >= CHECK_INTERVAL_SECONDS
}

fn mark_checked() {
    let Some(path) = state_file() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(path, now.to_string());
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.trim().trim_start_matches('v');
    if text.contains('-') {
        return None;
    }
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn split_url(url: &str) -> Result<(&str, String)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| AppError::msg(format!("不支持的更新地址: {url}")))?;
    let (host, path) = rest
        .split_once('/')
        .ok_or_else(|| AppError::msg(format!("更新地址缺少路径: {url}")))?;
    Ok((host, format!("/{path}")))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// 一个 WinHTTP 句柄；Drop 时关闭。
struct Internet(*mut c_void);

impl Drop for Internet {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// 同步 GET，返回响应体；只用于 GitHub API 与更新包下载。
fn http_get(host: &str, path: &str) -> Result<Vec<u8>> {
    unsafe {
        let session = WinHttpOpen(
            w!("window-cap-update/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(AppError::msg("WinHttpOpen 失败"));
        }
        let session = Internet(session);
        let _ = WinHttpSetTimeouts(session.0, 5_000, 5_000, 10_000, 30_000);

        // GitHub 下载地址会重定向到 objects.githubusercontent.com。
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS.to_ne_bytes();
        let _ = WinHttpSetOption(
            Some(session.0 as *const c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy),
        );

        let host_wide = wide(host);
        let connect = Internet(WinHttpConnect(
            session.0,
            PCWSTR(host_wide.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if connect.0.is_null() {
            return Err(AppError::msg("WinHttpConnect 失败"));
        }

        let path_wide = wide(path);
        let request = Internet(WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            PCWSTR(path_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(AppError::msg("WinHttpOpenRequest 失败"));
        }

        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n"
            .encode_utf16()
            .collect();
        let _ =
            windows::Win32::Networking::WinHttp::WinHttpAddRequestHeaders(request.0, &headers, 0);
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;

        let mut status = 0u32;
        let mut length = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut length,
            std::ptr::null_mut(),
        )?;
        if status != 200 {
            return Err(AppError::msg(format!("HTTP 状态码 {status}")));
        }

        let mut body = Vec::new();
        loop {
            let mut buffer = [0u8; 16 * 1024];
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr() as *mut c_void,
                buffer.len() as u32,
                &mut read,
            )?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
            if body.len() > 64 * 1024 * 1024 {
                return Err(AppError::msg("更新包超过 64 MB"));
            }
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_ignores_prerelease() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.12"), Some((0, 12, 0)));
        assert!(parse_version("v0.13.0-beta.1").is_none());
        assert!(parse_version("0.12.0") > parse_version("0.11.9"));
    }

    #[test]
    fn splits_download_url() {
        let (host, path) =
            split_url("https://github.com/HaroldLoui/windows-cap/releases/download/v0.12.0/a.msi")
                .expect("解析失败");
        assert_eq!(host, "github.com");
        assert_eq!(
            path,
            "/HaroldLoui/windows-cap/releases/download/v0.12.0/a.msi"
        );
    }

    #[test]
    fn parses_github_release_json() {
        let json = r#"{
            "tag_name": "v0.12.0",
            "html_url": "https://github.com/HaroldLoui/windows-cap/releases/tag/v0.12.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "window-cap-0.12.0.msi",
                "browser_download_url": "https://github.com/HaroldLoui/windows-cap/releases/download/v0.12.0/window-cap-0.12.0.msi",
                "size": 900000,
                "digest": "sha256:abc123"
            }]
        }"#;
        let release: ReleaseJson = serde_json::from_str(json).expect("解析失败");
        assert_eq!(release.tag_name, "v0.12.0");
        let asset = &release.assets[0];
        assert_eq!(asset.size, 900_000);
        assert_eq!(asset.digest.as_deref(), Some("sha256:abc123"));
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
