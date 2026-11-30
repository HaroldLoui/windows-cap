//! 贴图窗口：置顶悬浮卡片，支持拖动、缩放、复制、保存与关闭。

use std::ffi::c_void;
use std::ptr::null_mut;

use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, BeginPaint, CreateRoundRectRgn, CreateSolidBrush,
    DEFAULT_GUI_FONT, DeleteObject, EndPaint, FillRect, GetDC, GetStockObject, HFONT, HGDIOBJ,
    InvalidateRect, PAINTSTRUCT, ReleaseDC, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_CONTROL, VK_ESCAPE, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    EnumWindows, GetClassNameW, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, IsWindow, KillTimer, MF_SEPARATOR, MF_STRING, PostMessageW, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenu, ULW_ALPHA, UpdateLayeredWindow, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_TIMER, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::capture::Frame;
use crate::output::{clipboard, files};
use crate::platform::dib::Dib;
use crate::ui::kit::text as kit_text;
use crate::ui::kit::text::wide;
use crate::ui::toolbar::{PIN_ACTIONS_HEIGHT, PIN_ACTIONS_WIDTH, paint_pin_actions};
use crate::util::error::Result;

const PIN_CLASS: PCWSTR = w!("window_cap_pin");
const HINT_CLASS: PCWSTR = w!("window_cap_pin_hint");
const ZOOM_CLASS: PCWSTR = w!("window_cap_pin_zoom");
const ACTIONS_CLASS: PCWSTR = w!("window_cap_pin_actions");
const SHADOW: i32 = 18;
const MIN_SIZE: i32 = 40;
const MAX_SIZE: i32 = 8000;
const HINT_TIMER: usize = 1;
const ZOOM_TIMER: usize = 1;
const LAYER_CACHE_TIMER: usize = 2;
const LAYER_CACHE_MS: u32 = 400;
const ZOOM_HIDE_MS: u32 = 900;
const WM_MOUSELEAVE_EVENT: u32 = 0x02A3;
const HINT_TEXT: &str = "已贴图 · 拖动移动 · Ctrl+滚轮缩放 · Esc/双击关闭";

/// 提示条相对贴图的出现位置。
#[derive(Clone, Copy, PartialEq, Eq)]
enum HintPlacement {
    Right,
    Above,
}

/// 拖动起点：鼠标屏幕坐标与窗口屏幕坐标。
struct DragState {
    cursor: (i32, i32),
    window: (i32, i32),
}

/// 贴图主窗口的运行时状态。
struct PinState {
    image: Frame,
    drag: Option<DragState>,
    hint: HWND,
    zoom: HWND,
    actions: HWND,
    opacity: u8,
    layer: Option<Dib>,
}

/// 贴图操作条的运行时状态。
struct ActionsState {
    pin: HWND,
    hover: i32,
}

/// 创建贴图窗口，不阻塞调用线程。
pub fn show(image: Frame) -> Result<()> {
    unsafe {
        let hinstance = HINSTANCE(GetModuleHandleW(None)?.0);
        register_class(PIN_CLASS, pin_wndproc);
        register_class(HINT_CLASS, hint_wndproc);
        register_class(ZOOM_CLASS, zoom_wndproc);
        register_class(ACTIONS_CLASS, actions_wndproc);

        let raw_state = Box::into_raw(Box::new(PinState {
            image,
            drag: None,
            hint: HWND(null_mut()),
            zoom: HWND(null_mut()),
            actions: HWND(null_mut()),
            opacity: 255,
            layer: None,
        }));
        let width = (*raw_state).image.width as i32;
        let height = (*raw_state).image.height as i32;
        let window_width = width + SHADOW * 2;
        let window_height = height + SHADOW * 2;
        let x = (*raw_state).image.origin.0 - SHADOW;
        let y = (*raw_state).image.origin.1 - SHADOW;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PIN_CLASS,
            w!("window-cap pin"),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            window_width,
            window_height,
            None,
            None,
            Some(hinstance),
            Some(raw_state as *const c_void),
        );

        match hwnd {
            Ok(hwnd) => {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    window_width,
                    window_height,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
                if let Some(pin) = state(hwnd) {
                    update_layer(hwnd, pin);
                }
                let hint = show_hint(hwnd, HintPlacement::Right, HINT_TEXT, 3200);
                let actions = create_actions(hwnd);
                if let Some(pin) = state(hwnd) {
                    pin.hint = hint;
                    pin.actions = actions;
                }
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                ::log::info!(
                    "pinned window created: {}x{} at ({}, {})",
                    width,
                    height,
                    x + SHADOW,
                    y + SHADOW
                );
                Ok(())
            }
            Err(error) => {
                drop(Box::from_raw(raw_state));
                Err(error.into())
            }
        }
    }
}

/// 注册窗口类。
unsafe fn register_class(
    name: PCWSTR,
    wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) {
    unsafe {
        crate::ui::kit::window::register_class(
            name,
            wndproc,
            windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
        );
    }
}

/// 取得贴图窗口的可变状态。
unsafe fn state(hwnd: HWND) -> Option<&'static mut PinState> {
    unsafe { crate::ui::kit::window::state(hwnd) }
}

/// 同尺寸的连续更新复用位图；不透明度由分层窗口提交参数控制。
unsafe fn update_layer(hwnd: HWND, pin: &mut PinState) {
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_err() {
            return;
        }
        let width = rect.right.max(1) as u32;
        let height = rect.bottom.max(1) as u32;
        if !pin
            .layer
            .as_ref()
            .is_some_and(|layer| layer.width == width && layer.height == height)
        {
            // 先释放旧尺寸，避免缩放时同时持有两张位图。
            pin.layer = None;
            let Ok(mut layer) = Dib::new(width, height) else {
                return;
            };
            paint_layer(&pin.image, width as i32, height as i32, layer.pixels_mut());
            pin.layer = Some(layer);
        }
        let Some(layer) = &pin.layer else {
            return;
        };

        let screen = GetDC(None);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: pin.opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE {
            cx: width as i32,
            cy: height as i32,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            None,
            Some(&size),
            Some(layer.dc),
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, screen);
        // Win32 保留已提交的像素，空闲时可以回收本地位图。
        if SetTimer(Some(hwnd), LAYER_CACHE_TIMER, LAYER_CACHE_MS, None) == 0 {
            pin.layer = None;
        }
    }
}

fn paint_layer(image: &Frame, width: i32, height: i32, pixels: &mut [u8]) {
    let content_width = (width - SHADOW * 2).max(1);
    let content_height = (height - SHADOW * 2).max(1);
    for (y, row) in pixels.chunks_exact_mut(width as usize * 4).enumerate() {
        let y = y as i32;
        for (x, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as i32;
            if x >= SHADOW && x < width - SHADOW && y >= SHADOW && y < height - SHADOW {
                let source_x = (x - SHADOW) * image.width as i32 / content_width;
                let source_y = (y - SHADOW) * image.height as i32 / content_height;
                let source = ((source_y * image.width as i32 + source_x) * 4) as usize;
                *dst = [
                    image.bgra[source],
                    image.bgra[source + 1],
                    image.bgra[source + 2],
                    255,
                ];
            } else {
                let dx = ((SHADOW - x).max(x - (width - SHADOW - 1))).max(0) as f32;
                let dy = ((SHADOW - y).max(y - (height - SHADOW - 1))).max(0) as f32;
                let distance = (dx * dx + dy * dy).sqrt();
                let falloff = (1.0 - distance / SHADOW as f32).clamp(0.0, 1.0);
                *dst = [0, 0, 0, (130.0 * falloff.powf(1.5)) as u8];
            }
        }
    }
}

/// 在光标处弹出右键菜单并执行所选命令。
unsafe fn show_menu(hwnd: HWND) {
    unsafe {
        let Some(pin) = state(hwnd) else {
            return;
        };
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let copy = wide("复制");
        let save = wide("保存 PNG");
        let close = wide("关闭");
        let close_all_label = wide("关闭全部贴图");
        let _ = AppendMenuW(menu, MF_STRING, 1, PCWSTR(copy.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, 2, PCWSTR(save.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(close.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, 4, PCWSTR(close_all_label.as_ptr()));

        // 弹出前先置前台，关闭后补发 WM_NULL，确保菜单及时关闭。
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN,
            point.x,
            point.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));

        match command.0 {
            1 => {
                let _ = clipboard::put(&pin.image);
            }
            2 => {
                let path = pin_save_path();
                if let Err(error) = files::save_png(&pin.image, &path) {
                    ::log::warn!("pin save failed: {error}");
                }
            }
            3 => {
                let _ = DestroyWindow(hwnd);
            }
            4 => close_all(),
            _ => {}
        }
    }
}

/// 贴图窗口的消息处理：拖动、缩放、快捷键与销毁清理。
unsafe extern "system" fn pin_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            // 步骤 1：创建时保存状态；绘制完全由分层窗口负责。
            WM_NCCREATE => {
                crate::ui::kit::window::bind_from_create(hwnd, lparam);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut paint);
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            // 步骤 2：左键拖动窗口，并同步移动操作条。
            WM_LBUTTONDOWN => {
                if let Some(pin) = state(hwnd) {
                    let mut cursor = POINT::default();
                    let mut rect = RECT::default();
                    if GetCursorPos(&mut cursor).is_ok() && GetWindowRect(hwnd, &mut rect).is_ok() {
                        pin.drag = Some(DragState {
                            cursor: (cursor.x, cursor.y),
                            window: (rect.left, rect.top),
                        });
                        SetCapture(hwnd);
                    }
                }
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(pin) = state(hwnd)
                    && let Some(drag) = &pin.drag
                {
                    let mut cursor = POINT::default();
                    if GetCursorPos(&mut cursor).is_ok() {
                        let x = drag.window.0 + cursor.x - drag.cursor.0;
                        let y = drag.window.1 + cursor.y - drag.cursor.1;
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            x,
                            y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        reposition_actions(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                if let Some(pin) = state(hwnd) {
                    pin.drag = None;
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            // 步骤 3：Ctrl+滚轮缩放，Alt+滚轮调整不透明度。
            WM_MOUSEWHEEL => {
                let alt = GetKeyState(VK_MENU.0 as i32) < 0;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                if alt && let Some(pin) = state(hwnd) {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                    let step = if delta > 0 { 10 } else { -10 };
                    let opacity = (pin.opacity as i32 + step).clamp(40, 255) as u8;
                    if opacity != pin.opacity {
                        pin.opacity = opacity;
                        update_layer(hwnd, pin);
                    }
                    let percent = (pin.opacity as i32 * 100 / 255).clamp(0, 100);
                    show_toast(hwnd, &format!("不透明度 {percent}%"));
                } else if ctrl && let Some(pin) = state(hwnd) {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                    let factor = if delta > 0 { 1.1 } else { 1.0 / 1.1 };
                    let mut rect = RECT::default();
                    let mut cursor = POINT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok() && GetCursorPos(&mut cursor).is_ok() {
                        let old_w = (rect.right - rect.left).max(1);
                        let old_h = (rect.bottom - rect.top).max(1);
                        let old_content_w = (old_w - SHADOW * 2).max(1);
                        let old_content_h = (old_h - SHADOW * 2).max(1);
                        let new_content_w = ((old_content_w as f32 * factor) as i32)
                            .clamp(MIN_SIZE, MAX_SIZE.min(pin.image.width as i32 * 8));
                        let new_content_h = ((old_content_h as f32 * factor) as i32)
                            .clamp(MIN_SIZE, MAX_SIZE.min(pin.image.height as i32 * 8));
                        let new_w = new_content_w + SHADOW * 2;
                        let new_h = new_content_h + SHADOW * 2;
                        let ratio_x = new_w as f32 / old_w as f32;
                        let ratio_y = new_h as f32 / old_h as f32;
                        let x = cursor.x - ((cursor.x - rect.left) as f32 * ratio_x) as i32;
                        let y = cursor.y - ((cursor.y - rect.top) as f32 * ratio_y) as i32;
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            x,
                            y,
                            new_w,
                            new_h,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        let percent = ((new_content_w as f32 / pin.image.width as f32) * 100.0)
                            .round() as i32;
                        update_layer(hwnd, pin);
                        reposition_actions(hwnd);
                        show_zoom(hwnd, percent);
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == LAYER_CACHE_TIMER => {
                let _ = KillTimer(Some(hwnd), LAYER_CACHE_TIMER);
                if let Some(pin) = state(hwnd) {
                    pin.layer = None;
                }
                LRESULT(0)
            }
            // 步骤 4：Esc 关闭，Enter/Ctrl+S 保存，Ctrl+C 复制。
            WM_KEYDOWN => {
                let key = wparam.0 as u16;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                if key == VK_ESCAPE.0 {
                    let _ = DestroyWindow(hwnd);
                } else if key == 0x0D || (ctrl && key == b'S' as u16) {
                    pin_save(hwnd);
                } else if ctrl && key == b'C' as u16 {
                    pin_copy(hwnd);
                }
                LRESULT(0)
            }
            // 步骤 5：处理右键菜单与销毁清理。
            WM_RBUTTONUP => {
                show_menu(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // 先清除 USERDATA，避免子窗口销毁时回访主状态。
                if let Some(state) = crate::ui::kit::window::take_state::<PinState>(hwnd) {
                    if IsWindow(Some(state.hint)).as_bool() {
                        let _ = DestroyWindow(state.hint);
                    }
                    if IsWindow(Some(state.zoom)).as_bool() {
                        let _ = DestroyWindow(state.zoom);
                    }
                    if IsWindow(Some(state.actions)).as_bool() {
                        let _ = DestroyWindow(state.actions);
                    }
                    drop(state);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// 在贴图上方显示缩放百分比并定时隐藏。
unsafe fn show_zoom(pin: HWND, percent: i32) {
    unsafe {
        let Some(pin_state) = state(pin) else {
            return;
        };
        let mut rect = RECT::default();
        if GetWindowRect(pin, &mut rect).is_err() {
            return;
        }
        let content_width = (rect.right - rect.left - SHADOW * 2).max(1);
        let width = 78;
        let height = 30;
        let x = rect.left + SHADOW + (content_width - width) / 2;
        let mut y = rect.top + SHADOW - height - 8;
        if y < 8 {
            y = rect.top + SHADOW + 8;
        }
        let text = format!("{percent}%");
        let wide_text = wide(&text);
        ::log::debug!(
            "show_zoom percent={percent} anchor=({x},{y}) existing={}",
            IsWindow(Some(pin_state.zoom)).as_bool()
        );

        if IsWindow(Some(pin_state.zoom)).as_bool() {
            let _ = SetWindowTextW(pin_state.zoom, PCWSTR(wide_text.as_ptr()));
            let _ = SetWindowPos(
                pin_state.zoom,
                None,
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(pin_state.zoom), None, true);
            SetTimer(Some(pin_state.zoom), ZOOM_TIMER, ZOOM_HIDE_MS, None);
            return;
        }

        let Ok(hinstance) = GetModuleHandleW(None).map(|module| HINSTANCE(module.0)) else {
            return;
        };
        let zoom = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            ZOOM_CLASS,
            PCWSTR(wide_text.as_ptr()),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(zoom) => zoom,
            Err(error) => {
                ::log::warn!("zoom window create failed: {error}");
                return;
            }
        };
        let _ = ShowWindow(zoom, SW_SHOWNOACTIVATE);
        SetTimer(Some(zoom), ZOOM_TIMER, ZOOM_HIDE_MS, None);
        pin_state.zoom = zoom;
        ::log::debug!("zoom window created: {zoom:?}");
    }
}

/// 缩放提示窗口的消息处理。
unsafe extern "system" fn zoom_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut paint);
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let background = CreateSolidBrush(crate::ui::kit::theme::OVERLAY_DARK);
                FillRect(hdc, &rect, background);
                let _ = DeleteObject(HGDIOBJ(background.0));
                let border = CreateSolidBrush(crate::ui::kit::theme::OVERLAY_BORDER);
                let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &rect, border);
                let _ = DeleteObject(HGDIOBJ(border.0));

                let mut buffer = [0u16; 32];
                let length = GetWindowTextW(hwnd, &mut buffer);
                let text = String::from_utf16_lossy(&buffer[..length.max(0) as usize]);
                let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
                kit_text::draw_text_centered(
                    hdc,
                    &text,
                    &mut rect,
                    font,
                    crate::ui::kit::theme::OVERLAY_WHITE,
                );
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == ZOOM_TIMER {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// 复制贴图到剪贴板并提示结果。
unsafe fn pin_copy(pin: HWND) {
    unsafe {
        if let Some(state) = state(pin) {
            let _ = clipboard::put(&state.image);
        }
        show_toast(pin, "已复制");
    }
}

/// 保存 PNG 并提示结果。
unsafe fn pin_save(pin: HWND) {
    unsafe {
        let mut saved = false;
        if let Some(state) = state(pin) {
            let path = pin_save_path();
            match files::save_png(&state.image, &path) {
                Ok(_) => saved = true,
                Err(error) => ::log::warn!("pin save failed: {error}"),
            }
        }
        show_toast(
            pin,
            if saved {
                "已保存 PNG"
            } else {
                "保存失败"
            },
        );
    }
}

fn pin_save_path() -> std::path::PathBuf {
    let path = crate::app::config::Config::path(None);
    match crate::app::config::Config::load(&path) {
        Ok(config) => files::path_in(&config.save_dir()),
        Err(_) => files::default_path(),
    }
}

/// 关闭当前进程创建的全部贴图。
pub fn close_all() {
    unsafe {
        let pid = windows::Win32::System::Threading::GetCurrentProcessId();
        let mut windows: Vec<HWND> = Vec::new();
        let _ = EnumWindows(
            Some(collect_pin_windows),
            LPARAM(&mut windows as *mut Vec<HWND> as isize),
        );
        for hwnd in windows {
            let mut owner = 0u32;
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                hwnd,
                Some(&mut owner),
            );
            if owner == pid {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

unsafe extern "system" fn collect_pin_windows(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let windows = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    let mut class = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, &mut class) };
    if length > 0 && String::from_utf16_lossy(&class[..length as usize]) == "window_cap_pin" {
        windows.push(hwnd);
    }
    true.into()
}

/// 切换贴图鼠标穿透；操作条本身仍可点击恢复。
unsafe fn toggle_click_through(pin: HWND) {
    unsafe {
        let style = GetWindowLongPtrW(pin, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE);
        let next = style ^ (WS_EX_TRANSPARENT.0 as isize);
        SetWindowLongPtrW(
            pin,
            windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
            next,
        );
        let enabled = next & (WS_EX_TRANSPARENT.0 as isize) != 0;
        show_toast(
            pin,
            if enabled {
                "已开启鼠标穿透，点操作条恢复"
            } else {
                "已关闭鼠标穿透"
            },
        );
    }
}

/// 在贴图上方短暂显示提示。
unsafe fn show_toast(pin: HWND, text: &str) {
    unsafe {
        if let Some(state) = state(pin)
            && IsWindow(Some(state.hint)).as_bool()
        {
            let _ = DestroyWindow(state.hint);
            state.hint = HWND(null_mut());
        }
        let hint = show_hint(pin, HintPlacement::Above, text, 1800);
        if let Some(state) = state(pin) {
            state.hint = hint;
        }
    }
}

/// 创建提示条并定时关闭。
unsafe fn show_hint(pin: HWND, placement: HintPlacement, text: &str, duration: u32) -> HWND {
    unsafe {
        let Ok(hinstance) = GetModuleHandleW(None).map(|module| HINSTANCE(module.0)) else {
            return HWND(null_mut());
        };
        let screen_width = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
        );
        let screen_height = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
        );
        let mut pin_rect = RECT::default();
        if GetWindowRect(pin, &mut pin_rect).is_err() {
            return HWND(null_mut());
        }
        let content_left = pin_rect.left + SHADOW;
        let content_top = pin_rect.top + SHADOW;
        let content_bottom = pin_rect.bottom - SHADOW;
        let content_width = (pin_rect.right - pin_rect.left - SHADOW * 2).max(1);

        let measure_dc = GetDC(None);
        let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
        let (text_width, text_height) = kit_text::text_size(measure_dc, text, font);
        let _ = ReleaseDC(None, measure_dc);

        let width = text_width + 24;
        let height = text_height + 14;
        let (mut x, mut y) = match placement {
            HintPlacement::Right => (content_left + content_width + 12, content_top),
            HintPlacement::Above => (
                content_left + (content_width - width) / 2,
                content_top - height - 8,
            ),
        };
        if x + width > screen_width - 8 {
            x = content_left - width - 12;
        }
        if x < 8 {
            x = 8;
        }
        if y < 8 {
            y = content_bottom + 8;
        }
        if y + height > screen_height - 8 {
            y = screen_height - height - 8;
        }

        let title = wide(text);
        let hint = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            HINT_CLASS,
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(hint) => hint,
            Err(_) => return HWND(null_mut()),
        };
        let _ = ShowWindow(hint, SW_SHOWNOACTIVATE);
        SetTimer(Some(hint), HINT_TIMER, duration, None);
        hint
    }
}

/// 返回操作条中命中的按钮序号。
fn action_hit(x: i32, y: i32) -> Option<usize> {
    if !(6..36).contains(&y) {
        return None;
    }
    for index in 0..4 {
        let left = 6 + index * 34;
        if x >= left && x < left + 30 {
            return Some(index as usize);
        }
    }
    None
}

/// 计算操作条相对贴图的屏幕位置。
fn actions_position(pin_rect: &RECT) -> (i32, i32) {
    let content_top = pin_rect.top + SHADOW;
    let content_bottom = pin_rect.bottom - SHADOW;
    let content_right = pin_rect.right - SHADOW;
    let x = (content_right - PIN_ACTIONS_WIDTH).max(8);
    let mut y = content_top - PIN_ACTIONS_HEIGHT - 8;
    if y < 8 {
        y = content_bottom + 8;
    }
    (x, y)
}

/// 创建贴图操作条窗口。
unsafe fn create_actions(pin: HWND) -> HWND {
    unsafe {
        let Ok(hinstance) = GetModuleHandleW(None).map(|module| HINSTANCE(module.0)) else {
            return HWND(null_mut());
        };
        let mut pin_rect = RECT::default();
        if GetWindowRect(pin, &mut pin_rect).is_err() {
            return HWND(null_mut());
        }
        let (x, y) = actions_position(&pin_rect);
        let raw_state = Box::into_raw(Box::new(ActionsState { pin, hover: -1 }));
        let actions = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            ACTIONS_CLASS,
            w!("window-cap pin actions"),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            PIN_ACTIONS_WIDTH,
            PIN_ACTIONS_HEIGHT,
            None,
            None,
            Some(hinstance),
            Some(raw_state as *const c_void),
        ) {
            Ok(actions) => actions,
            Err(_) => {
                drop(Box::from_raw(raw_state));
                return HWND(null_mut());
            }
        };
        let _ = ShowWindow(actions, SW_SHOWNOACTIVATE);
        let region = CreateRoundRectRgn(0, 0, PIN_ACTIONS_WIDTH, PIN_ACTIONS_HEIGHT, 20, 20);
        if !region.is_invalid() {
            let _ = SetWindowRgn(actions, Some(region), true);
        }
        actions
    }
}

/// 跟随贴图重新定位操作条。
unsafe fn reposition_actions(pin: HWND) {
    unsafe {
        let Some(state) = state(pin) else {
            return;
        };
        if !IsWindow(Some(state.actions)).as_bool() {
            return;
        }
        let mut pin_rect = RECT::default();
        if GetWindowRect(pin, &mut pin_rect).is_err() {
            return;
        }
        let (x, y) = actions_position(&pin_rect);
        let _ = SetWindowPos(
            state.actions,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// 操作条窗口的消息处理。
unsafe extern "system" fn actions_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_NCCREATE => {
                crate::ui::kit::window::bind_from_create(hwnd, lparam);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut paint);
                if let Some(actions) = actions_state(hwnd) {
                    let hover = (actions.hover >= 0).then_some(actions.hover as usize);
                    paint_pin_actions(hdc, hover);
                }
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(actions) = actions_state(hwnd) {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let hover = action_hit(x, y).map(|index| index as i32).unwrap_or(-1);
                    if actions.hover != hover {
                        actions.hover = hover;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut track);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE_EVENT => {
                if let Some(actions) = actions_state(hwnd) {
                    actions.hover = -1;
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let Some(actions) = actions_state(hwnd) else {
                    return LRESULT(0);
                };
                let _ = SetForegroundWindow(actions.pin);
                let _ = SetFocus(Some(actions.pin));
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(index) = action_hit(x, y) {
                    match index {
                        0 => pin_copy(actions.pin),
                        1 => pin_save(actions.pin),
                        2 => toggle_click_through(actions.pin),
                        3 => {
                            let _ = DestroyWindow(actions.pin);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Some(state) = crate::ui::kit::window::take_state::<ActionsState>(hwnd) {
                    drop(state);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// 取得操作条窗口的可变状态。
unsafe fn actions_state(hwnd: HWND) -> Option<&'static mut ActionsState> {
    unsafe { crate::ui::kit::window::state(hwnd) }
}

/// 提示条窗口的消息处理。
unsafe extern "system" fn hint_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut paint);
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let background = CreateSolidBrush(crate::ui::kit::theme::OVERLAY_DARK);
                FillRect(hdc, &rect, background);
                let _ = DeleteObject(HGDIOBJ(background.0));

                let mut buffer = [0u16; 256];
                let length = GetWindowTextW(hwnd, &mut buffer);
                let text = String::from_utf16_lossy(&buffer[..length.max(0) as usize]);
                let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
                kit_text::draw_text_centered(
                    hdc,
                    &text,
                    &mut rect,
                    font,
                    crate::ui::kit::theme::OVERLAY_WHITE,
                );
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == HINT_TIMER {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_LBUTTONDOWN => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_layer_scales_into_opaque_pixels_and_keeps_the_shadow() {
        let image = Frame {
            width: 2,
            height: 1,
            origin: (0, 0),
            bgra: vec![10, 20, 30, 0, 40, 50, 60, 0],
        };
        let width = 2 * SHADOW + 4;
        let height = 2 * SHADOW + 2;
        let mut pixels = vec![0xff; (width * height * 4) as usize];
        paint_layer(&image, width, height, &mut pixels);
        let pixels = pixels.as_chunks::<4>().0;
        let sample = |x, y| pixels[(y * width + x) as usize];
        assert_eq!(sample(0, 0), [0; 4]);
        assert_eq!(sample(SHADOW, SHADOW), [10, 20, 30, 255]);
        assert_eq!(sample(SHADOW + 1, SHADOW + 1), [10, 20, 30, 255]);
        assert_eq!(sample(SHADOW + 2, SHADOW), [40, 50, 60, 255]);
        let shadow = sample(SHADOW, SHADOW - 1);
        assert_eq!(&shadow[..3], &[0; 3]);
        assert!((1..130).contains(&shadow[3]));
    }
}
