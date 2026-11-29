//! 全局主题色：ARGB 供 GDI+ 使用，COLORREF 供 GDI 使用。

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::COLORREF;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

pub const ACCENT: u32 = 0xFFFF_9B2E;
pub const ACCENT_COLORREF: COLORREF = COLORREF(0x002E_9BFF);

pub const PANEL_BG: u32 = 0xF21B_1B20;
pub const PANEL_BORDER: u32 = 0xFF3A_3A42;
pub const ICON_COLOR: u32 = 0xFFE8_E8EC;
pub const ICON_DIM: u32 = 0xFF6E_6E76;
pub const HOVER_BG: u32 = 0xFF2E_2E36;
pub const ACTIVE_ICON: u32 = 0xFF1A_1A1A;
pub const CLOSE_COLOR: u32 = 0xFFFF_7870;
pub const CLOSE_HOVER: u32 = 0xCC7A_2A28;
pub const SEPARATOR: u32 = 0x40FF_FFFF;

pub const WINDOW_BG: COLORREF = COLORREF(0x0020_1B1B);
pub const WINDOW_TEXT: COLORREF = COLORREF(0x00EC_E8E8);
pub const WINDOW_BORDER: COLORREF = COLORREF(0x0042_3A3A);
pub const WINDOW_HOVER: COLORREF = COLORREF(0x0036_2E2E);
pub const WINDOW_ACCENT_TEXT: COLORREF = COLORREF(0x001A_1A1A);

pub const CARD_BG: COLORREF = COLORREF(0x0024_1F1F);
pub const CARD_BORDER: COLORREF = COLORREF(0x0033_2C2C);
pub const FIELD_BG: COLORREF = COLORREF(0x002B_2525);

pub const TOGGLE_OFF: COLORREF = COLORREF(0x0055_4D4D);
pub const TOGGLE_KNOB: COLORREF = COLORREF(0x00F2_F2F5);

pub const OVERLAY_DARK: COLORREF = COLORREF(0x0020_2020);
pub const OVERLAY_WHITE: COLORREF = COLORREF(0x00FF_FFFF);
pub const OVERLAY_BORDER: COLORREF = COLORREF(0x0080_8080);

pub const ICON_COLORREF: COLORREF = COLORREF(0x00E8_E8EC);

/// 是否启用了 Windows 高对比度。
pub fn high_contrast() -> bool {
    let mut info = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size_of::<HIGHCONTRASTW>() as u32,
            Some(&mut info as *mut HIGHCONTRASTW as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    ok && info.dwFlags.contains(HCF_HIGHCONTRASTON)
}
