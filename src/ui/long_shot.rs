//! 长截图：隐藏遮罩后手动滚动，用悬浮控制条继续抓帧/完成/取消。

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EndPaint, HDC, HFONT, HGDIOBJ, InvalidateRect,
    PAINTSTRUCT, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows::Win32::Graphics::GdiPlus::{
    FlushIntentionSync, GdipCreateFromHDC, GdipDeleteGraphics, GdipFlush, GdipSetSmoothingMode,
    GpGraphics, SmoothingModeAntiAlias,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, HCURSOR, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IsWindow, LoadCursorW,
    MSG, PostQuitMessage, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SetCursor, SetWindowPos, ShowWindow, TranslateMessage, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::capture::stitch::{AddOutcome, Stitcher};
use crate::capture::{CaptureBackend, Frame, GdiBackend, RectI, VirtualScreen, monitors};
use crate::ui::kit::dpi::scale_from_dpi;
use crate::ui::kit::shapes::{fill_rounded, stroke_rounded};
use crate::ui::kit::text as kit_text;
use crate::ui::kit::theme::{
    ACCENT, HOVER_BG, ICON_COLORREF, PANEL_BG, PANEL_BORDER, WINDOW_ACCENT_TEXT,
};
use crate::ui::kit::window;
use crate::util::error::{AppError, Result};

const CLASS_NAME: PCWSTR = w!("window_cap_long_shot");
const WM_MOUSELEAVE_EVENT: u32 = 0x02A3;
const BUTTON_BG: u32 = 0xFF2A_2A31;

/// 控制条动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarAction {
    Continue,
    Finish,
    Cancel,
}

/// 控制条窗口状态。
struct BarState {
    status: String,
    frames: u32,
    width: u32,
    height: u32,
    scale: f32,
    font: HFONT,
    hover: i32,
    action: Option<BarAction>,
}

impl Drop for BarState {
    fn drop(&mut self) {
        unsafe {
            if !self.font.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }
}

/// 长截图会话：返回 None 表示用户取消。
pub fn capture(area: RectI, max_height: i64) -> Result<Option<Frame>> {
    let screen = VirtualScreen::current();
    if !screen.contains(area) {
        return Err(AppError::msg(format!(
            "长截图区域 {area} 超出虚拟桌面 {}x{} @ ({}, {})",
            screen.width, screen.height, screen.x, screen.y
        )));
    }
    let target = VirtualScreen {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    };

    let mut backend = GdiBackend;
    // 遮罩刚关闭，等目标窗口重绘再抓第一帧。
    std::thread::sleep(Duration::from_millis(150));
    let first = backend.capture(target)?;
    let mut stitcher = Stitcher::new(first, max_height);
    let bar = ControlBar::create(area)?;
    let mut frames = 1u32;
    let mut status = "滚动页面后点“继续抓帧”".to_string();

    loop {
        bar.update(&status, frames, stitcher.width(), stitcher.height());
        bar.show();
        match bar.wait() {
            BarAction::Continue => {
                bar.hide();
                let _ = unsafe { DwmFlush() };
                std::thread::sleep(Duration::from_millis(120));
                let frame = backend.capture(target)?;
                match stitcher.add(frame) {
                    AddOutcome::Appended {
                        rows,
                        truncated,
                        fixed_header,
                        fixed_footer,
                    } => {
                        if rows > 0 {
                            frames += 1;
                        }
                        status = if truncated {
                            "已达最大高度，点“完成”保存".to_string()
                        } else if fixed_header || fixed_footer {
                            "已拼接；检测到固定页头/页脚，可能重复".to_string()
                        } else {
                            format!("已拼接 +{rows} 行，继续滚动或点“完成”")
                        };
                    }
                    AddOutcome::NoScroll => {
                        status = "画面未滚动，请滚动后重试".to_string();
                    }
                    AddOutcome::NoOverlap {
                        fixed_header,
                        fixed_footer,
                    } => {
                        status = if fixed_header || fixed_footer {
                            "未找到重叠：可能有固定页头/页脚".to_string()
                        } else {
                            "未找到重叠区域，请调整滚动幅度后重试".to_string()
                        };
                    }
                    AddOutcome::Ambiguous => {
                        status = "重叠不唯一（页面内容重复），请换位置重试".to_string();
                    }
                    AddOutcome::SizeMismatch => {
                        status = "画面尺寸变化，无法拼接".to_string();
                    }
                }
            }
            BarAction::Finish => {
                bar.destroy();
                return Ok(Some(stitcher.finish()));
            }
            BarAction::Cancel => {
                bar.destroy();
                return Ok(None);
            }
        }
    }
}

/// 悬浮控制条窗口。
struct ControlBar {
    hwnd: HWND,
}

impl ControlBar {
    /// 在选区外侧创建控制条。
    fn create(area: RectI) -> Result<Self> {
        let (host, scale) = host_for(area);
        let margin = (8.0 * scale).round() as i32;
        let width = ((760.0 * scale).round() as i32).clamp(320, (host.width - margin * 2).max(320));
        let height = (86.0 * scale).round() as i32;
        let gap = (8.0 * scale).round() as i32;

        let below = area.y + area.height + gap;
        let y = if below + height <= host.y + host.height - margin {
            below
        } else {
            (area.y - gap - height).max(host.y + margin)
        };
        let x = area.x.clamp(
            host.x + margin,
            (host.x + host.width - width - margin).max(host.x + margin),
        );

        let font = unsafe { kit_text::create_font(scale) };
        let state = Box::new(BarState {
            status: "滚动页面后点“继续抓帧”".to_string(),
            frames: 1,
            width: area.width as u32,
            height: area.height as u32,
            scale,
            font,
            hover: -1,
            action: None,
        });
        let raw = Box::into_raw(state);
        unsafe {
            window::register_class(CLASS_NAME, bar_wndproc, CS_HREDRAW | CS_VREDRAW);
            let hinstance = HINSTANCE(GetModuleHandleW(None)?.0);
            let hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("window-cap 长截图"),
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(hinstance),
                Some(raw as *const c_void),
            ) {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    drop(Box::from_raw(raw));
                    return Err(error.into());
                }
            };

            let region = CreateRoundRectRgn(0, 0, width, height, 24, 24);
            if !region.is_invalid() {
                let _ = SetWindowRgn(hwnd, Some(region), true);
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
            );
            Ok(Self { hwnd })
        }
    }

    /// 更新状态文字与尺寸标签。
    fn update(&self, status: &str, frames: u32, width: u32, height: u32) {
        unsafe {
            if let Some(state) = window::state::<BarState>(self.hwnd)
                && (state.status != status
                    || state.frames != frames
                    || state.width != width
                    || state.height != height)
            {
                state.status = status.to_string();
                state.frames = frames;
                state.width = width;
                state.height = height;
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }

    fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// 运行控制条消息循环，直到用户点击按钮。
    fn wait(&self) -> BarAction {
        loop {
            let mut message = MSG::default();
            let result = unsafe { GetMessageW(&mut message, None, 0, 0).0 };
            if result <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        unsafe {
            let state = window::state::<BarState>(self.hwnd);
            state
                .and_then(|state| state.action.take())
                .unwrap_or(BarAction::Cancel)
        }
    }

    fn destroy(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl Drop for ControlBar {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// 选区所属显示器与缩放系数。
fn host_for(area: RectI) -> (VirtualScreen, f32) {
    let list = monitors();
    list.iter()
        .map(|monitor| {
            let overlap = overlap_area(monitor.rect.as_rect(), area);
            (monitor, overlap)
        })
        .max_by_key(|(_, overlap)| *overlap)
        .filter(|(_, overlap)| *overlap > 0)
        .map(|(monitor, _)| {
            (
                monitor.rect,
                scale_from_dpi(monitor.dpi_x.max(monitor.dpi_y)),
            )
        })
        .unwrap_or((VirtualScreen::current(), 1.0))
}

fn overlap_area(left: RectI, right: RectI) -> i64 {
    let width = (left.x + left.width).min(right.x + right.width) - left.x.max(right.x);
    let height = (left.y + left.height).min(right.y + right.height) - left.y.max(right.y);
    if width > 0 && height > 0 {
        width as i64 * height as i64
    } else {
        0
    }
}

fn button_rects(width: i32, height: i32, scale: f32) -> [RectI; 3] {
    let button_height = (40.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let continue_width = (112.0 * scale).round() as i32;
    let finish_width = (72.0 * scale).round() as i32;
    let cancel_width = (64.0 * scale).round() as i32;
    let right = width - (12.0 * scale).round() as i32;
    let y = (height - button_height) / 2;

    let cancel_x = right - cancel_width;
    let finish_x = cancel_x - gap - finish_width;
    let continue_x = finish_x - gap - continue_width;
    [
        RectI::new(continue_x, y, continue_width, button_height),
        RectI::new(finish_x, y, finish_width, button_height),
        RectI::new(cancel_x, y, cancel_width, button_height),
    ]
}

fn hit_button(x: i32, y: i32, width: i32, height: i32, scale: f32) -> Option<usize> {
    button_rects(width, height, scale).iter().position(|rect| {
        x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
    })
}

/// 控制条窗口过程。
unsafe extern "system" fn bar_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_NCCREATE => {
                window::bind_from_create(hwnd, lparam);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint_bar(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let Some(state) = window::state::<BarState>(hwnd) else {
                    return LRESULT(0);
                };
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let x = loword(lparam.0);
                let y = hiword(lparam.0);
                let hover = hit_button(
                    x,
                    y,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    state.scale,
                )
                .map(|index| index as i32)
                .unwrap_or(-1);
                if state.hover != hover {
                    state.hover = hover;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut track);
                LRESULT(0)
            }
            WM_MOUSELEAVE_EVENT => {
                if let Some(state) = window::state::<BarState>(hwnd) {
                    state.hover = -1;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let Some(state) = window::state::<BarState>(hwnd) else {
                    return LRESULT(0);
                };
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                let Some(index) = hit_button(
                    loword(lparam.0),
                    hiword(lparam.0),
                    width,
                    height,
                    state.scale,
                ) else {
                    return LRESULT(0);
                };
                state.action = Some(match index {
                    0 => BarAction::Continue,
                    1 => BarAction::Finish,
                    _ => BarAction::Cancel,
                });
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or(HCURSOR(null_mut()));
                let _ = SetCursor(Some(cursor));
                LRESULT(1)
            }
            WM_NCHITTEST => LRESULT(HTCLIENT as isize),
            WM_DESTROY => {
                if let Some(state) = window::take_state::<BarState>(hwnd) {
                    drop(state);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// 绘制控制条面板、状态文字与三个按钮。
unsafe fn paint_bar(hwnd: HWND) {
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut paint);
        let Some(state) = window::state::<BarState>(hwnd) else {
            let _ = EndPaint(hwnd, &paint);
            return;
        };
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let width = client.right - client.left;
        let height = client.bottom - client.top;
        let scale = state.scale;

        let mut graphics: *mut GpGraphics = null_mut();
        if GdipCreateFromHDC(hdc, &mut graphics).0 != 0 || graphics.is_null() {
            let _ = EndPaint(hwnd, &paint);
            return;
        }
        let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        fill_rounded(
            graphics,
            1.0,
            1.0,
            (width - 2) as f32,
            (height - 2) as f32,
            12.0 * scale,
            PANEL_BG,
        );
        stroke_rounded(
            graphics,
            1.0,
            1.0,
            (width - 2) as f32,
            (height - 2) as f32,
            12.0 * scale,
            PANEL_BORDER,
            1.0 * scale,
        );

        let buttons = button_rects(width, height, scale);
        for (index, rect) in buttons.iter().enumerate() {
            let hovered = state.hover == index as i32;
            let background = if index == 0 {
                ACCENT
            } else if hovered {
                HOVER_BG
            } else {
                BUTTON_BG
            };
            fill_rounded(
                graphics,
                rect.x as f32,
                rect.y as f32,
                rect.width as f32,
                rect.height as f32,
                8.0 * scale,
                background,
            );
            if index > 0 {
                stroke_rounded(
                    graphics,
                    rect.x as f32,
                    rect.y as f32,
                    rect.width as f32,
                    rect.height as f32,
                    8.0 * scale,
                    PANEL_BORDER,
                    scale,
                );
            }
        }
        let _ = GdipFlush(graphics, FlushIntentionSync);

        let padding = (14.0 * scale).round() as i32;
        let text_width = (buttons[0].x - padding * 2).max(80);
        let half = (height - padding * 2) / 2;
        draw_text_left(
            hdc,
            &state.status,
            RECT {
                left: padding,
                top: padding,
                right: padding + text_width,
                bottom: padding + half,
            },
            state.font,
            ICON_COLORREF,
        );
        draw_text_left(
            hdc,
            &format!(
                "已抓 {} 帧 · {}×{}",
                state.frames, state.width, state.height
            ),
            RECT {
                left: padding,
                top: padding + half,
                right: padding + text_width,
                bottom: padding + half * 2,
            },
            state.font,
            COLORREF(0x0090_9098),
        );

        let labels = ["继续抓帧", "完成", "取消"];
        for (index, rect) in buttons.iter().enumerate() {
            let mut text_rect = RECT {
                left: rect.x,
                top: rect.y,
                right: rect.x + rect.width,
                bottom: rect.y + rect.height,
            };
            let color = if index == 0 {
                WINDOW_ACCENT_TEXT
            } else {
                ICON_COLORREF
            };
            kit_text::draw_text_centered(hdc, labels[index], &mut text_rect, state.font, color);
        }

        let _ = GdipDeleteGraphics(graphics);
        let _ = EndPaint(hwnd, &paint);
    }
}

unsafe fn draw_text_left(hdc: HDC, text: &str, mut rect: RECT, font: HFONT, color: COLORREF) {
    unsafe {
        let old = windows::Win32::Graphics::Gdi::SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let mut wide = kit_text::wide(text);
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        windows::Win32::Graphics::Gdi::SelectObject(hdc, old);
    }
}

fn loword(value: isize) -> i32 {
    (value as u32 & 0xFFFF) as i16 as i32
}

fn hiword(value: isize) -> i32 {
    ((value as u32 >> 16) & 0xFFFF) as i16 as i32
}
