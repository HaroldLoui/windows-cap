//! 托盘图标与右键菜单。

use std::mem::size_of;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    ExtractIconExW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HICON, HMENU, IDI_APPLICATION,
    LoadIconW, MF_CHECKED, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenu, WM_APP, WM_NULL,
};
use windows::core::PCWSTR;

use crate::ui::kit::text::wide;
use crate::util::error::{AppError, Result};

/// 托盘回调消息。
pub const WM_TRAY: u32 = WM_APP + 10;
const TRAY_ID: u32 = 1;

/// 托盘菜单动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Capture,
    DelayedCapture,
    Settings,
    OpenConfig,
    OpenLogs,
    OpenScreenshots,
    ExportConfig,
    ImportConfig,
    ResetConfig,
    About,
    CloseAllPins,
    ToggleAutostart,
    DownloadUpdate,
    Quit,
}

impl TrayCommand {
    fn id(self) -> usize {
        match self {
            Self::Capture => 1,
            Self::DelayedCapture => 2,
            Self::Settings => 3,
            Self::OpenConfig => 4,
            Self::OpenLogs => 5,
            Self::OpenScreenshots => 6,
            Self::ExportConfig => 7,
            Self::ImportConfig => 8,
            Self::ResetConfig => 9,
            Self::About => 10,
            Self::CloseAllPins => 11,
            Self::ToggleAutostart => 12,
            Self::DownloadUpdate => 13,
            Self::Quit => 14,
        }
    }

    fn from_id(id: usize) -> Option<Self> {
        match id {
            1 => Some(Self::Capture),
            2 => Some(Self::DelayedCapture),
            3 => Some(Self::Settings),
            4 => Some(Self::OpenConfig),
            5 => Some(Self::OpenLogs),
            6 => Some(Self::OpenScreenshots),
            7 => Some(Self::ExportConfig),
            8 => Some(Self::ImportConfig),
            9 => Some(Self::ResetConfig),
            10 => Some(Self::About),
            11 => Some(Self::CloseAllPins),
            12 => Some(Self::ToggleAutostart),
            13 => Some(Self::DownloadUpdate),
            14 => Some(Self::Quit),
            _ => None,
        }
    }
}

/// 菜单条目：分隔线或可点击项。
#[derive(Debug, PartialEq, Eq)]
enum MenuEntry {
    Separator,
    Item {
        id: usize,
        label: String,
        checked: bool,
    },
}

/// 按当前状态生成菜单条目（纯函数，便于单测）。
fn menu_entries(
    autostart: bool,
    capture_label: &str,
    update_version: Option<&str>,
) -> Vec<MenuEntry> {
    let mut entries = vec![
        MenuEntry::Item {
            id: TrayCommand::Capture.id(),
            label: format!("截图    {capture_label}"),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::DelayedCapture.id(),
            label: "延迟 3 秒截图".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::Settings.id(),
            label: "设置...".to_string(),
            checked: false,
        },
    ];
    if let Some(version) = update_version {
        entries.push(MenuEntry::Item {
            id: TrayCommand::DownloadUpdate.id(),
            label: format!("下载更新 v{version}"),
            checked: false,
        });
    }
    entries.extend([
        MenuEntry::Separator,
        MenuEntry::Item {
            id: TrayCommand::OpenConfig.id(),
            label: "打开配置".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::OpenLogs.id(),
            label: "打开日志目录".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::OpenScreenshots.id(),
            label: "打开截图目录".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::ExportConfig.id(),
            label: "导出配置到剪贴板".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::ImportConfig.id(),
            label: "从剪贴板导入配置".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::ResetConfig.id(),
            label: "恢复默认配置".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::About.id(),
            label: "关于".to_string(),
            checked: false,
        },
        MenuEntry::Item {
            id: TrayCommand::CloseAllPins.id(),
            label: "关闭全部贴图".to_string(),
            checked: false,
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            id: TrayCommand::ToggleAutostart.id(),
            label: "开机自启".to_string(),
            checked: autostart,
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            id: TrayCommand::Quit.id(),
            label: "退出".to_string(),
            checked: false,
        },
    ]);
    entries
}

/// 托盘图标及其菜单。
pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    added: bool,
}

impl Tray {
    /// 添加托盘图标。
    pub fn add(hwnd: HWND, tooltip: &str) -> Result<Self> {
        let icon = load_icon()?;
        let mut data = base_data(hwnd, icon);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        copy_wide(tooltip, &mut data.szTip);

        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.0 == 0 {
            return Err(AppError::msg("添加托盘图标失败"));
        }

        let mut overflow_hint = false;
        unsafe {
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);

            let identifier = NOTIFYICONIDENTIFIER {
                cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
                hWnd: hwnd,
                uID: TRAY_ID,
                guidItem: windows::core::GUID::default(),
            };
            match Shell_NotifyIconGetRect(&identifier) {
                Ok(rect) => {
                    if rect.right <= rect.left || rect.bottom <= rect.top {
                        overflow_hint = true;
                    }
                    ::log::info!(
                        "tray icon registered: ({}, {})-({}, {})",
                        rect.left,
                        rect.top,
                        rect.right,
                        rect.bottom
                    );
                }
                Err(error) => {
                    overflow_hint = true;
                    ::log::warn!("tray icon rect query failed: {error}");
                }
            }
        }

        let tray = Self {
            hwnd,
            icon,
            added: true,
        };
        if overflow_hint {
            tray.notify(
                "如果看不到 window-cap 图标，请在 Win11 托盘溢出区把它固定出来",
                false,
            );
        }
        Ok(tray)
    }

    /// 更新悬停提示。
    pub fn set_tooltip(&self, tooltip: &str) {
        let mut data = base_data(self.hwnd, self.icon);
        data.uFlags = NIF_TIP;
        copy_wide(tooltip, &mut data.szTip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// 显示气泡通知。
    pub fn notify(&self, message: &str, is_error: bool) {
        let mut data = base_data(self.hwnd, self.icon);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };
        copy_wide("window-cap", &mut data.szInfoTitle);
        copy_wide(message, &mut data.szInfo);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// 弹出右键菜单并返回用户选择。
    pub fn show_menu(
        &self,
        autostart: bool,
        capture_label: &str,
        update_version: Option<&str>,
    ) -> Option<TrayCommand> {
        // 步骤 1：构建菜单项。
        let menu = unsafe { CreatePopupMenu().ok()? };

        unsafe {
            for entry in menu_entries(autostart, capture_label, update_version) {
                match entry {
                    MenuEntry::Item { id, label, checked } => {
                        let flags = if checked {
                            MF_STRING | MF_CHECKED
                        } else {
                            MF_STRING
                        };
                        append(menu, flags, id, &label);
                    }
                    MenuEntry::Separator => append(menu, MF_SEPARATOR, 0, ""),
                }
            }

            // 步骤 2：置前并弹出菜单。
            let mut point = POINT::default();
            let _ = GetCursorPos(&mut point);
            let _ = SetForegroundWindow(self.hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN,
                point.x,
                point.y,
                Some(0),
                self.hwnd,
                None,
            );
            // 步骤 3：销毁菜单并补发 WM_NULL，避免菜单残留。
            let _ = DestroyMenu(menu);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));

            TrayCommand::from_id(command.0 as usize)
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.added {
            let data = base_data(self.hwnd, self.icon);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
            self.added = false;
        }
    }
}

fn load_icon() -> Result<HICON> {
    if let Ok(executable) = std::env::current_exe() {
        let wide_path = wide(&executable.to_string_lossy());
        let mut large = HICON(std::ptr::null_mut());
        let mut small = HICON(std::ptr::null_mut());
        let count = unsafe {
            ExtractIconExW(
                PCWSTR(wide_path.as_ptr()),
                0,
                Some(&mut large),
                Some(&mut small),
                1,
            )
        };
        if count > 0 {
            let icon = if !small.0.is_null() { small } else { large };
            if !icon.0.is_null() {
                return Ok(icon);
            }
        }
    }

    unsafe {
        LoadIconW(None, IDI_APPLICATION)
            .map_err(|error| AppError::msg(format!("加载托盘图标失败: {error}")))
    }
}

fn base_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ID;
    data.hIcon = icon;
    data
}

unsafe fn append(
    menu: HMENU,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    text: &str,
) {
    unsafe {
        if text.is_empty() {
            let _ = AppendMenuW(menu, flags, id, PCWSTR::null());
        } else {
            let wide = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
        }
    }
}

fn copy_wide(text: &str, destination: &mut [u16]) {
    let source = wide(text);
    let length = source.len().min(destination.len());
    destination[..length].copy_from_slice(&source[..length]);
    if length == destination.len() {
        destination[length - 1] = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu_labels(autostart: bool, update: Option<&str>) -> Vec<String> {
        menu_entries(autostart, "Ctrl+Alt+A", update)
            .into_iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item { label, .. } => Some(label),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn menu_contains_open_and_about_entries() {
        let labels = menu_labels(false, None);
        assert!(labels.iter().any(|label| label.starts_with("截图")));
        assert!(labels.iter().any(|label| label == "延迟 3 秒截图"));
        assert!(labels.iter().any(|label| label == "设置..."));
        assert!(labels.iter().any(|label| label == "打开配置"));
        assert!(labels.iter().any(|label| label == "打开日志目录"));
        assert!(labels.iter().any(|label| label == "打开截图目录"));
        assert!(labels.iter().any(|label| label == "导出配置到剪贴板"));
        assert!(labels.iter().any(|label| label == "从剪贴板导入配置"));
        assert!(labels.iter().any(|label| label == "恢复默认配置"));
        assert!(labels.iter().any(|label| label == "关于"));
        assert!(labels.iter().any(|label| label == "关闭全部贴图"));
        assert!(labels.iter().any(|label| label == "开机自启"));
        assert_eq!(labels.last().map(String::as_str), Some("退出"));

        assert!(!labels.iter().any(|label| label.contains("重新加载配置")));
        assert!(!labels.iter().any(|label| label.contains("上次选区")));
    }

    #[test]
    fn menu_ids_are_unique_and_map_back() {
        let mut ids = Vec::new();
        for entry in menu_entries(true, "Ctrl+Alt+B", None) {
            if let MenuEntry::Item { id, .. } = entry {
                assert!(!ids.contains(&id), "菜单 ID 重复: {id}");
                assert!(
                    TrayCommand::from_id(id).is_some(),
                    "菜单 ID 没有对应命令: {id}"
                );
                ids.push(id);
            }
        }
        assert_eq!(ids.len(), 13);
    }

    #[test]
    fn autostart_flag_sets_checkmark() {
        let checked = menu_entries(true, "Ctrl+Alt+A", None);
        assert!(checked.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item {
                label,
                checked: true,
                ..
            } if label == "开机自启"
        )));

        let unchecked = menu_entries(false, "Ctrl+Alt+A", None);
        assert!(unchecked.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item {
                label,
                checked: false,
                ..
            } if label == "开机自启"
        )));
    }

    #[test]
    fn update_item_only_appears_when_available() {
        assert!(
            !menu_labels(false, None)
                .iter()
                .any(|label| label.contains("下载更新"))
        );
        let labels = menu_labels(false, Some("0.12.0"));
        assert!(labels.iter().any(|label| label == "下载更新 v0.12.0"));
    }
}
