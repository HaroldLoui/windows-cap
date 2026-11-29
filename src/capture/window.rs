//! 前台窗口矩形，用于“截窗口”动作。

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, IsIconic, IsWindowVisible,
};

use crate::capture::{RectI, VirtualScreen};

/// 返回当前前台窗口在虚拟桌面中的可见矩形；不可用返回 None。
pub fn foreground_window_rect() -> Option<RectI> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let screen = VirtualScreen::current();
        let left = rect.left.max(screen.x);
        let top = rect.top.max(screen.y);
        let right = rect.right.min(screen.x + screen.width);
        let bottom = rect.bottom.min(screen.y + screen.height);
        if right - left < 2 || bottom - top < 2 {
            return None;
        }
        Some(RectI::new(left, top, right - left, bottom - top))
    }
}
