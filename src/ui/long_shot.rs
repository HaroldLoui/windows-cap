//! 长截图：选区持续自动抓帧，右侧实时预览，底部复制/取消。

use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::null_mut;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CombineRgn, CreateRectRgn, CreateSolidBrush, DRAW_TEXT_FORMAT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, EndPaint, FillRect, FrameRect, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
    PAINTSTRUCT, RGN_OR, SRCCOPY, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, HCURSOR, HTCLIENT, HWND_TOPMOST, IDC_ARROW, KillTimer, LoadCursorW,
    MSG, PostQuitMessage, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SetCursor, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_TIMER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::capture::stitch::{AddOutcome, Stitcher};
use crate::capture::{CaptureBackend, Frame, GdiBackend, RectI, VirtualScreen, monitors};
use crate::platform::dib::Dib;
use crate::ui::kit::dpi::scale_from_dpi;
use crate::ui::kit::text as kit_text;
use crate::ui::kit::theme::{
    ACCENT_COLORREF, CARD_BG, ICON_COLORREF, OVERLAY_DARK, OVERLAY_WHITE, WINDOW_ACCENT_TEXT,
};
use crate::ui::kit::window;
use crate::util::error::{AppError, Result};

const CLASS_NAME: PCWSTR = w!("window_cap_long_shot");
const TIMER_TICK: usize = 1;
const TICK_MS: u32 = 200;
const WM_MOUSELEAVE_EVENT: u32 = 0x02A3;

/// 长截图会话动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Copy,
    Cancel,
}

/// 会话的界面布局。
struct Layout {
    area: RectI,
    host: VirtualScreen,
    scale: f32,
    /// 边框窗口（包含滚动区边框、标签与底部按钮）。
    border: RectI,
    /// 相对于边框窗口左上角。
    frame: RectI,
    label: RectI,
    action: RectI,
    thickness: i32,
    preview: RectI,
}

thread_local! {
    static SESSION: RefCell<Option<Box<Session>>> = const { RefCell::new(None) };
}

/// 长截图会话的运行时状态。
struct Session {
    target: VirtualScreen,
    scale: f32,
    stitcher: Option<Stitcher>,
    font: HFONT,
    small_font: HFONT,
    accent: HBRUSH,
    dark: HBRUSH,
    white: HBRUSH,
    card: HBRUSH,
    hover_brush: HBRUSH,
    border_hwnd: HWND,
    preview_hwnd: HWND,
    layout: Layout,
    preview_dib: Option<Dib>,
    preview_dirty: bool,
    status: String,
    status_error: bool,
    hover: i32,
    action: Option<Action>,
    previous: Option<Frame>,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            for font in [self.font, self.small_font] {
                if !font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
            for brush in [
                self.accent,
                self.dark,
                self.white,
                self.card,
                self.hover_brush,
            ] {
                if !brush.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
            }
        }
    }
}

/// 进入长截图模式；返回 None 表示用户取消。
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
    std::thread::sleep(Duration::from_millis(150));
    let first = backend.capture(target)?;
    let (host, scale) = host_for(area);
    let layout = build_layout(area, host, scale);

    let session = Session {
        target,
        scale,
        stitcher: Some(Stitcher::new(first, max_height)),
        font: unsafe { kit_text::create_font(scale) },
        small_font: unsafe { kit_text::create_font_with_height(-((12.0 * scale) as i32).max(10)) },
        accent: unsafe { CreateSolidBrush(ACCENT_COLORREF) },
        dark: unsafe { CreateSolidBrush(OVERLAY_DARK) },
        white: unsafe { CreateSolidBrush(OVERLAY_WHITE) },
        card: unsafe { CreateSolidBrush(CARD_BG) },
        hover_brush: unsafe { CreateSolidBrush(COLORREF(0x0036_2E2E)) },
        border_hwnd: HWND(null_mut()),
        preview_hwnd: HWND(null_mut()),
        layout,
        preview_dib: None,
        preview_dirty: true,
        status: "滚动页面，自动拼接".to_string(),
        status_error: false,
        hover: -1,
        action: None,
        previous: None,
    };
    SESSION.with(|slot| *slot.borrow_mut() = Some(Box::new(session)));

    let create = (|| -> Result<(HWND, HWND)> {
        let layout = current_layout()?;
        let border = unsafe {
            create_window(
                layout.border,
                "window-cap scroll area",
                true,
                layout.frame,
                layout.thickness,
                layout.label,
                layout.action,
            )?
        };
        let preview = match unsafe {
            create_window(
                layout.preview,
                "window-cap long preview",
                false,
                RectI::new(0, 0, 0, 0),
                0,
                RectI::new(0, 0, 0, 0),
                RectI::new(0, 0, 0, 0),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                unsafe {
                    let _ = DestroyWindow(border);
                }
                return Err(error);
            }
        };
        Ok((border, preview))
    })();

    let (border, preview) = match create {
        Ok(windows) => windows,
        Err(error) => {
            SESSION.with(|slot| drop(slot.borrow_mut().take()));
            return Err(error);
        }
    };
    SESSION.with(|slot| {
        if let Some(session) = slot.borrow_mut().as_mut() {
            session.border_hwnd = border;
            session.preview_hwnd = preview;
        }
    });
    unsafe {
        for hwnd in [border, preview] {
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
        }
        let _ = ShowWindow(border, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(preview, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            border,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
        );
        let _ = SetTimer(Some(border), TIMER_TICK, TICK_MS, None);
    }

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0).0 } > 0 {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    unsafe {
        let _ = KillTimer(Some(border), TIMER_TICK);
        let _ = DestroyWindow(preview);
        let _ = DestroyWindow(border);
    }
    let mut session = SESSION.with(|slot| slot.borrow_mut().take());
    let Some(session) = session.as_mut() else {
        return Ok(None);
    };
    let action = session.action;
    let frame = session.stitcher.take().map(Stitcher::finish);
    match action {
        Some(Action::Copy) => Ok(frame),
        _ => Ok(None),
    }
}

fn current_layout() -> Result<Layout> {
    SESSION.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|session| Layout {
                area: session.layout.area,
                host: session.layout.host,
                scale: session.layout.scale,
                border: session.layout.border,
                frame: session.layout.frame,
                label: session.layout.label,
                action: session.layout.action,
                thickness: session.layout.thickness,
                preview: session.layout.preview,
            })
            .ok_or_else(|| AppError::msg("长截图会话丢失"))
    })
}

/// 计算边框、预览与按钮窗口的位置。
fn build_layout(area: RectI, host: VirtualScreen, scale: f32) -> Layout {
    let margin = (8.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let label_height = (24.0 * scale).round() as i32;
    let label_gap = (4.0 * scale).round() as i32;
    let thickness = (2.0 * scale).round().max(2.0) as i32;

    let label_above = area.y - label_height - label_gap >= host.y + margin;
    let frame = RectI::new(
        area.x - thickness,
        area.y - thickness,
        area.width + thickness * 2,
        area.height + thickness * 2,
    );
    let label_screen = if label_above {
        RectI::new(
            frame.x,
            frame.y - label_gap - label_height,
            (160.0 * scale).round().min(frame.width as f32) as i32,
            label_height,
        )
    } else {
        RectI::new(0, 0, 0, 0)
    };

    let action_width = (200.0 * scale).round() as i32;
    let action_height = (48.0 * scale).round() as i32;
    let action_x = (area.x + area.width - action_width).clamp(
        host.x + margin,
        (host.x + host.width - action_width - margin).max(host.x + margin),
    );
    let below = frame.y + frame.height + gap;
    let above = frame.y - gap - action_height;
    let action_y = if below + action_height <= host.y + host.height - margin {
        below
    } else if above >= host.y + margin {
        above
    } else {
        (frame.y + frame.height - action_height - gap).max(host.y + margin)
    };
    let action_screen = RectI::new(action_x, action_y, action_width, action_height);

    // 边框窗口覆盖：滚动区边框 + 标签 + 底部按钮。
    let left = frame.x.min(label_screen.x).min(action_screen.x);
    let top = frame.y.min(label_screen.y).min(action_screen.y);
    let right = (frame.x + frame.width)
        .max(label_screen.x + label_screen.width)
        .max(action_screen.x + action_screen.width);
    let bottom = (frame.y + frame.height)
        .max(label_screen.y + label_screen.height)
        .max(action_screen.y + action_screen.height);
    let border = RectI::new(left, top, right - left, bottom - top);
    let to_local = |rect: RectI| RectI::new(rect.x - left, rect.y - top, rect.width, rect.height);

    let preview_width = ((220.0 * scale).round() as i32)
        .min((host.width / 3).max(120))
        .max(120);
    let preview_height = area.height.min((host.height - margin * 2).max(160));
    let right_x = area.x + area.width + gap;
    let left_x = area.x - gap - preview_width;
    let preview_x = if right_x + preview_width <= host.x + host.width - margin {
        right_x
    } else if left_x >= host.x + margin {
        left_x
    } else {
        (host.x + host.width - preview_width - margin).max(host.x + margin)
    };
    let preview_y = area.y.clamp(
        host.y + margin,
        (host.y + host.height - preview_height - margin).max(host.y + margin),
    );

    Layout {
        area,
        host,
        scale,
        border,
        frame: to_local(frame),
        label: if label_screen.width > 0 {
            to_local(label_screen)
        } else {
            RectI::new(0, 0, 0, 0)
        },
        action: to_local(action_screen),
        thickness,
        preview: RectI::new(preview_x, preview_y, preview_width, preview_height),
    }
}

/// 创建长截图用的小窗口；`border` 会设置成只有边框和标签的区域。
unsafe fn create_window(
    rect: RectI,
    title: &str,
    border: bool,
    frame: RectI,
    thickness: i32,
    label: RectI,
    action: RectI,
) -> Result<HWND> {
    unsafe {
        window::register_class(CLASS_NAME, long_wndproc, CS_HREDRAW | CS_VREDRAW);
        let hinstance = HINSTANCE(GetModuleHandleW(None)?.0);
        let title = kit_text::wide(title);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            None,
            None,
            Some(hinstance),
            None,
        )?;
        if border {
            let region = CreateRectRgn(0, 0, 0, 0);
            let add = |x0: i32, y0: i32, x1: i32, y1: i32| {
                let part = CreateRectRgn(x0, y0, x1, y1);
                let _ = CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
                let _ = DeleteObject(HGDIOBJ(part.0));
            };
            let left = frame.x;
            let top = frame.y;
            let right = frame.x + frame.width;
            let bottom = frame.y + frame.height;
            add(left, top, right, top + thickness);
            add(left, bottom - thickness, right, bottom);
            add(left, top, left + thickness, bottom);
            add(right - thickness, top, right, bottom);
            if label.width > 0 {
                add(
                    label.x,
                    label.y,
                    label.x + label.width,
                    label.y + label.height,
                );
            }
            add(
                action.x,
                action.y,
                action.x + action.width,
                action.y + action.height,
            );
            let _ = SetWindowRgn(hwnd, Some(region), true);
        }
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        Ok(hwnd)
    }
}

/// 选区所属显示器与缩放系数。
fn host_for(area: RectI) -> (VirtualScreen, f32) {
    let list = monitors();
    list.iter()
        .map(|monitor| (monitor, overlap_area(monitor.rect.as_rect(), area)))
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

unsafe extern "system" fn long_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            with_session(|session| session.paint(hwnd));
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TICK {
                with_session(|session| session.tick());
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            with_session(|session| session.mouse_move(hwnd, lparam));
            LRESULT(0)
        }
        WM_MOUSELEAVE_EVENT => {
            with_session(|session| {
                if hwnd == session.border_hwnd {
                    session.hover = -1;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_session(|session| session.click(hwnd, lparam));
            LRESULT(0)
        }
        WM_SETCURSOR => {
            unsafe {
                let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or(HCURSOR(null_mut()));
                let _ = SetCursor(Some(cursor));
            }
            LRESULT(1)
        }
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn with_session<R>(f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    SESSION.with(|slot| slot.borrow_mut().as_mut().map(|session| f(session)))
}

impl Session {
    /// 按窗口分发绘制。
    fn paint(&mut self, hwnd: HWND) {
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            if hwnd == self.border_hwnd {
                self.paint_border(hdc);
            } else if hwnd == self.preview_hwnd {
                self.paint_preview(hdc);
            }
            let _ = EndPaint(hwnd, &paint);
        }
    }

    /// 绘制选区边框与“截图滚动区域”标签。
    unsafe fn paint_border(&self, hdc: HDC) {
        unsafe {
            let layout = &self.layout;
            let thickness = layout.thickness;
            let frame = layout.frame;
            fill(hdc, frame.x, frame.y, frame.width, thickness, self.accent);
            fill(
                hdc,
                frame.x,
                frame.y + frame.height - thickness,
                frame.width,
                thickness,
                self.accent,
            );
            fill(hdc, frame.x, frame.y, thickness, frame.height, self.accent);
            fill(
                hdc,
                frame.x + frame.width - thickness,
                frame.y,
                thickness,
                frame.height,
                self.accent,
            );

            if layout.label.width > 0 {
                let label = layout.label;
                let rect = RECT {
                    left: label.x,
                    top: label.y,
                    right: label.x + label.width,
                    bottom: label.y + label.height,
                };
                let _ = FillRect(hdc, &rect, self.dark);
                let _ = FrameRect(hdc, &rect, self.accent);
                let mut text_rect = rect;
                kit_text::draw_text_centered(
                    hdc,
                    "截图滚动区域",
                    &mut text_rect,
                    self.small_font,
                    OVERLAY_WHITE,
                );
            }
            self.paint_actions(hdc, layout.action);
        }
    }

    /// 绘制右侧实时预览：标题、状态、拼接缩略图。
    unsafe fn paint_preview(&mut self, hdc: HDC) {
        unsafe {
            let mut client = RECT::default();
            let _ = GetClientRect(self.preview_hwnd, &mut client);
            let width = client.right - client.left;
            let height = client.bottom - client.top;
            let scale = self.scale;
            let padding = (8.0 * scale).round() as i32;
            let header_height = (26.0 * scale).round() as i32;
            let status_height = (20.0 * scale).round() as i32;

            let background = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            let _ = FillRect(hdc, &background, self.card);
            let _ = FrameRect(hdc, &background, self.accent);

            let title = "预览区域";
            draw_text(
                hdc,
                title,
                RECT {
                    left: padding,
                    top: padding,
                    right: width - padding * 2,
                    bottom: padding + header_height,
                },
                self.small_font,
                ICON_COLORREF,
                DT_LEFT,
            );
            if let Some(stitcher) = &self.stitcher {
                let (_, image_width, image_height) = stitcher.pixels();
                draw_text(
                    hdc,
                    &format!("{image_width}×{image_height}"),
                    RECT {
                        left: padding,
                        top: padding,
                        right: width - padding,
                        bottom: padding + header_height,
                    },
                    self.small_font,
                    ICON_COLORREF,
                    DT_RIGHT,
                );
            }
            let status_color = if self.status_error {
                COLORREF(0x00FF_9B2E)
            } else {
                COLORREF(0x0090_9098)
            };
            draw_text(
                hdc,
                &self.status,
                RECT {
                    left: padding,
                    top: padding + header_height,
                    right: width - padding,
                    bottom: padding + header_height + status_height,
                },
                self.small_font,
                status_color,
                DT_LEFT,
            );

            let image_top = padding + header_height + status_height;
            let image_width = width - padding * 2;
            let image_height = height - image_top - padding;
            if image_width <= 0 || image_height <= 0 {
                return;
            }
            let needs_rebuild = self.preview_dirty
                || self
                    .preview_dib
                    .as_ref()
                    .map(|dib| dib.width != image_width as u32 || dib.height != image_height as u32)
                    .unwrap_or(true);
            if needs_rebuild {
                self.rebuild_preview(image_width, image_height);
            }
            if let Some(dib) = &self.preview_dib {
                let _ = BitBlt(
                    hdc,
                    padding,
                    image_top,
                    image_width,
                    image_height,
                    Some(dib.dc),
                    0,
                    0,
                    SRCCOPY,
                );
            }
        }
    }

    /// 用最近邻把拼接图缩到预览 DIB；只保留底部可见部分。
    fn rebuild_preview(&mut self, width: i32, height: i32) {
        self.preview_dirty = false;
        if width <= 0 || height <= 0 {
            self.preview_dib = None;
            return;
        }
        let Ok(mut dib) = Dib::new(width as u32, height as u32) else {
            self.preview_dib = None;
            return;
        };
        let Some(stitcher) = &self.stitcher else {
            self.preview_dib = Some(dib);
            return;
        };
        let (pixels, source_width, source_height) = stitcher.pixels();
        if source_width == 0 || source_height == 0 {
            self.preview_dib = Some(dib);
            return;
        }

        let (source_w, source_h) = (source_width as i32, source_height as i32);
        let destination = dib.pixels_mut();
        for pixel in destination.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[0x24, 0x1F, 0x1F, 255]);
        }
        let scale = width as f32 / source_w as f32;
        let full_height = (source_h as f32 * scale).round().max(1.0) as i32;
        let (source_y, source_rows, target_y, target_rows) = if full_height <= height {
            (0, source_h, height - full_height, full_height)
        } else {
            let visible = ((height as f32 / scale).ceil() as i32).max(1);
            ((source_h - visible).max(0), visible, 0, height)
        };

        for dy in 0..target_rows {
            let sy = (source_y + (dy as f32 * source_rows as f32 / target_rows as f32) as i32)
                .clamp(0, source_h - 1);
            let target_row = ((target_y + dy) as usize) * width as usize;
            for dx in 0..width {
                let sx =
                    ((dx as f32 * source_w as f32 / width as f32) as i32).clamp(0, source_w - 1);
                let source = (sy as usize * source_w as usize + sx as usize) * 4;
                let target = (target_row + dx as usize) * 4;
                destination[target..target + 4].copy_from_slice(&pixels[source..source + 4]);
                destination[target + 3] = 255;
            }
        }
        self.preview_dib = Some(dib);
    }

    /// 绘制底部“复制 / 取消”操作条。
    fn paint_actions(&self, hdc: HDC, area: RectI) {
        let scale = self.scale;
        let panel = RECT {
            left: area.x,
            top: area.y,
            right: area.x + area.width,
            bottom: area.y + area.height,
        };
        unsafe {
            let _ = FillRect(hdc, &panel, self.dark);
            let _ = FrameRect(hdc, &panel, self.accent);
            let buttons = action_buttons(area, scale);
            let labels = ["复制", "取消"];
            for (index, rect) in buttons.iter().enumerate() {
                let brush = if index == 0 {
                    self.accent
                } else if self.hover == index as i32 {
                    self.hover_brush
                } else {
                    self.card
                };
                let button = RECT {
                    left: rect.x,
                    top: rect.y,
                    right: rect.x + rect.width,
                    bottom: rect.y + rect.height,
                };
                let _ = FillRect(hdc, &button, brush);
                let _ = FrameRect(hdc, &button, self.accent);
                let mut text_rect = button;
                let color = if index == 0 {
                    WINDOW_ACCENT_TEXT
                } else {
                    ICON_COLORREF
                };
                kit_text::draw_text_centered(hdc, labels[index], &mut text_rect, self.font, color);
            }
        }
    }

    /// 定时抓帧并尝试拼接。
    fn tick(&mut self) {
        // 目标窗口也可能是 TopMost，定时把两个浮层抬到最前。
        self.raise_windows();
        let Some(stitcher) = self.stitcher.as_mut() else {
            return;
        };
        let mut backend = GdiBackend;
        let frame = match backend.capture(self.target) {
            Ok(frame) => frame,
            Err(error) => {
                self.set_status(format!("抓帧失败: {error}"), true);
                return;
            }
        };
        let stable = self
            .previous
            .as_ref()
            .map(|previous| previous.bgra == frame.bgra)
            .unwrap_or(false);
        let previous = self.previous.take();
        self.previous = Some(frame);
        if !stable {
            if previous.is_some() {
                self.set_status("滚动中…".to_string(), false);
            }
            return;
        }
        let Some(frame) = previous else {
            return;
        };
        let outcome = stitcher.add(frame);
        match outcome {
            AddOutcome::Appended {
                rows,
                truncated,
                fixed_header,
                fixed_footer,
            } => {
                let status = if truncated {
                    "已达最大高度，点“复制”保存".to_string()
                } else if fixed_header || fixed_footer {
                    "已拼接（检测到固定页头/页脚）".to_string()
                } else {
                    format!(
                        "已拼接 +{rows} 行 · {}×{}",
                        stitcher.width(),
                        stitcher.height()
                    )
                };
                self.set_status(status, false);
                self.preview_dirty = true;
            }
            AddOutcome::NoScroll => {}
            AddOutcome::NoOverlap {
                fixed_header,
                fixed_footer,
            } => {
                let status = if fixed_header || fixed_footer {
                    "未找到重叠：可能有固定页头/页脚".to_string()
                } else {
                    "未找到重叠，请慢一点滚动".to_string()
                };
                self.set_status(status, true);
            }
            AddOutcome::Ambiguous => {
                self.set_status("页面内容重复，请慢一点滚动".to_string(), true);
            }
            AddOutcome::SizeMismatch => {
                self.set_status("画面尺寸变化，无法拼接".to_string(), true);
            }
        }
    }

    /// 把边框、预览和操作条重新抬到最前，避免目标窗口是 TopMost 时被压住。
    fn raise_windows(&self) {
        unsafe {
            for hwnd in [self.border_hwnd, self.preview_hwnd] {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
        }
    }

    fn set_status(&mut self, status: String, error: bool) {
        if self.status == status && self.status_error == error {
            return;
        }
        self.status = status;
        self.status_error = error;
        unsafe {
            let _ = InvalidateRect(Some(self.preview_hwnd), None, false);
        }
    }

    fn mouse_move(&mut self, hwnd: HWND, lparam: LPARAM) {
        if hwnd != self.border_hwnd {
            return;
        }
        let hover = action_buttons(self.layout.action, self.scale)
            .iter()
            .position(|rect| {
                let (x, y) = (loword(lparam.0), hiword(lparam.0));
                x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
            })
            .map(|index| index as i32)
            .unwrap_or(-1);
        if self.hover != hover {
            self.hover = hover;
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        unsafe {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut track);
        }
    }

    fn click(&mut self, hwnd: HWND, lparam: LPARAM) {
        if hwnd != self.border_hwnd {
            return;
        }
        let index = action_buttons(self.layout.action, self.scale)
            .iter()
            .position(|rect| {
                let (x, y) = (loword(lparam.0), hiword(lparam.0));
                x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
            });
        let Some(index) = index else {
            return;
        };
        self.action = Some(if index == 0 {
            Action::Copy
        } else {
            Action::Cancel
        });
        unsafe {
            PostQuitMessage(0);
        }
    }
}

fn action_buttons(area: RectI, scale: f32) -> [RectI; 2] {
    let padding = (8.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let button_height = area.height - padding * 2;
    let copy_width = (90.0 * scale).round() as i32;
    let cancel_width = (70.0 * scale).round() as i32;
    let total = copy_width + gap + cancel_width;
    let left = area.x + ((area.width - total) / 2).max(padding);
    [
        RectI::new(left, area.y + padding, copy_width, button_height),
        RectI::new(
            left + copy_width + gap,
            area.y + padding,
            cancel_width,
            button_height,
        ),
    ]
}

/// 在矩形内绘制单行文字。
unsafe fn draw_text(
    hdc: HDC,
    text: &str,
    mut rect: RECT,
    font: HFONT,
    color: COLORREF,
    align: DRAW_TEXT_FORMAT,
) {
    unsafe {
        let old = windows::Win32::Graphics::Gdi::SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let mut wide = kit_text::wide(text);
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        windows::Win32::Graphics::Gdi::SelectObject(hdc, old);
    }
}

unsafe fn fill(hdc: HDC, x: i32, y: i32, width: i32, height: i32, brush: HBRUSH) {
    unsafe {
        let rect = RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
        let _ = FillRect(hdc, &rect, brush);
    }
}

fn loword(value: isize) -> i32 {
    (value as u32 & 0xFFFF) as i16 as i32
}

fn hiword(value: isize) -> i32 {
    ((value as u32 >> 16) & 0xFFFF) as i16 as i32
}
