//! 全屏遮罩：冻结帧、选区、标注与工具栏。

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateSolidBrush, DeleteObject, EndPaint, FillRect, FrameRect,
    GetStockObject, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, NULL_BRUSH, PAINTSTRUCT, SRCCOPY,
    SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext, ImmGetVirtualKey};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT,
    VK_PROCESSKEY, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    HCURSOR, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, IsWindow, KillTimer, LoadCursorW, MSG, PostThreadMessageW, SW_SHOW,
    SWP_SHOWWINDOW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW,
    ShowWindow, TranslateMessage, WM_APP, WM_CREATE, WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCHITTEST,
    WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::annotate::{Document, Point, Shape, ShapeKind, render};
use crate::capture::{Frame, MonitorInfo, RectI, VirtualScreen, monitors};
use crate::output::clipboard;
use crate::platform::dib::Dib;
use crate::ui::kit::dpi::{scale_from_dpi, scale_from_hwnd};
use crate::ui::kit::text as kit_text;
use crate::ui::kit::text::create_font;
use crate::ui::selection::{EndResult, HANDLE_HIT_TOLERANCE, Handle, SelectionState};
use crate::ui::text_edit::{TextEditor, WM_TEXT_CANCEL, WM_TEXT_COMMIT};
use crate::ui::toolbar::{COLORS, TOOLS, Tool, Toolbar, ToolbarAction, ToolbarState};
use crate::util::error::Result;

const CLASS_NAME: PCWSTR = w!("window_cap_overlay");
const WM_FINISHED: u32 = WM_APP + 1;
const TIMER_SCRIPT: usize = 1;
const TIMER_TOOLTIP: usize = 2;
const TIMER_COPY: usize = 3;

/// 放大镜采样的源像素边长（15×15）。
const MAGNIFIER_SAMPLES: i32 = 15;
/// 每个源像素的默认放大倍数（再乘以屏幕 DPI）。
const MAGNIFIER_ZOOM: f32 = 8.0;

/// 遮罩启动选项。
#[derive(Clone, Copy, Debug, Default)]
pub struct OverlayOptions {
    /// 脚本化测试选区；设置后延时自动确认。
    pub scripted: Option<RectI>,
    /// 脚本确认前的延时（毫秒）。
    pub script_delay_ms: u32,
    /// 是否允许贴图（常驻模式为 true）。
    pub allow_pin: bool,
    /// 是否允许进入长截图模式（常驻模式为 true）。
    pub allow_long: bool,
    /// 唤起截图前的前台窗口矩形；“截窗口”动作用。
    pub window: Option<RectI>,
}

/// 输出行为枚举
#[derive(Clone, Copy, Debug)]
pub enum OutputAction {
    Copy,
    Save,
}

/// 遮罩关闭后的结果。
pub enum OverlayResult {
    /// 已确认：输出图像与对应选区。
    Confirmed {
        image: Frame,
        rect: RectI,
        action: OutputAction,
    },
    /// 已贴图：仅输出图像。
    Pinned { image: Frame },
    /// 进入长截图模式：只带选区，由调用方在主线程继续采集。
    LongShot { rect: RectI },
    /// 已取消。
    Cancelled,
}

/// 打开全屏遮罩，等待用户确认、贴图或取消。
pub fn select(frame: Frame, area: VirtualScreen, options: OverlayOptions) -> Result<OverlayResult> {
    // 步骤 1：准备压暗帧、合成缓冲与初始选区。
    let dimmed = dim_bgra(&frame.bgra);
    let dim = Dib::from_bgra(frame.width, frame.height, &dimmed)?;
    let composed = Dib::new(area.width as u32, area.height as u32)?;

    let mut selection = SelectionState::new();
    let mut document = None;
    if let Some(rect) = options.scripted {
        selection.set_selection(rect);
        document = Some(Document::from_frame(&frame, rect)?);
    }

    unsafe {
        // 步骤 2：注册窗口类并创建置顶遮罩窗口。
        let hinstance = HINSTANCE(GetModuleHandleW(None)?.0);
        crate::ui::kit::window::register_class(
            CLASS_NAME,
            overlay_wndproc,
            CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        );

        let monitors = monitors();
        let (cursor_x, cursor_y) = cursor_position();
        let hint_monitor = host_monitor(&monitors, cursor_x, cursor_y, area);
        ::log::debug!(
            "overlay monitors={} hint={hint_monitor:?} cursor=({cursor_x}, {cursor_y})",
            monitors.len()
        );
        let previous_foreground = GetForegroundWindow();

        let mut overlay = Box::new(Overlay {
            hwnd: HWND(null_mut()),
            area,
            monitors,
            hint_monitor,
            allow_pin: options.allow_pin,
            allow_long: options.allow_long,
            window: options.window,
            frame,
            dim,
            composed,
            document,
            selection,
            tool: Tool::Select,
            color: COLORS[0],
            width: 4.0,
            highlight_alpha: 0x80,
            arrow_filled: true,
            text_background: 0,
            drag: None,
            text_editor: None,
            editing_text: None,
            region_editor: false,
            text_scale: 1.0,
            toolbar: None,
            result: None,
            pointer: Pointer::Cross,
            fonts: Vec::new(),
            accent: CreateSolidBrush(crate::ui::kit::theme::ACCENT_COLORREF),
            white: CreateSolidBrush(crate::ui::kit::theme::OVERLAY_WHITE),
            dark: CreateSolidBrush(crate::ui::kit::theme::OVERLAY_DARK),
            ui_scale: 1.0,
            started: Instant::now(),
            first_paint_ms: None,
            paints: 0,
            paint_total_ms: 0.0,
            toolbar_hover: None,
            tooltip_action: None,
            cursor: (cursor_x, cursor_y),
            previous_foreground,
            magnifier_on: false,
            copied_color: None,
        });

        let pointer = (&mut *overlay) as *mut Overlay;
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("window-cap"),
            WS_POPUP,
            area.x,
            area.y,
            area.width,
            area.height,
            None,
            None,
            Some(hinstance),
            Some(pointer as *const c_void),
        ) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                drop(overlay);
                return Err(error.into());
            }
        };
        // 步骤 3：初始化 DPI、字体与工具栏，显示并聚焦窗口。
        overlay.hwnd = hwnd;
        overlay.ui_scale = scale_from_hwnd(hwnd);
        overlay.fonts = build_fonts(&overlay.monitors, overlay.ui_scale);
        overlay.refresh_toolbar();

        // 遮罩自身禁用 IME，避免按键变为 VK_PROCESSKEY；文字编辑框会另建上下文。
        let _ = ImmAssociateContext(hwnd, HIMC(null_mut()));

        let transitions_disabled: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &transitions_disabled as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            area.x,
            area.y,
            area.width,
            area.height,
            SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        force_foreground(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = SetCursor(Some(overlay.pointer.handle()));
        let _ = UpdateWindow(hwnd);

        if options.scripted.is_some() {
            SetTimer(
                Some(hwnd),
                TIMER_SCRIPT,
                options.script_delay_ms.max(10),
                None,
            );
        }

        // 步骤 4：运行消息循环，直到窗口结束。
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.message == WM_FINISHED {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        // 步骤 5：销毁窗口、恢复前台窗口并汇总结果。
        if IsWindow(Some(hwnd)).0 != 0 {
            let _ = DestroyWindow(hwnd);
        }

        let result = overlay.result.take().unwrap_or(OverlayResult::Cancelled);
        let previous = overlay.previous_foreground;
        let paints = overlay.paints;
        let average_paint_ms = if paints > 0 {
            overlay.paint_total_ms / paints as f64
        } else {
            0.0
        };
        if !previous.0.is_null() && IsWindow(Some(previous)).0 != 0 {
            let _ = SetForegroundWindow(previous);
        }

        ::log::info!(
            "overlay closed: paints={} first_paint_ms={:?} avg_paint_ms={:.1}",
            paints,
            overlay.first_paint_ms,
            average_paint_ms
        );

        drop(overlay);
        Ok(result)
    }
}

/// 标注拖拽状态：文档坐标下的起点、当前点与画笔轨迹。
struct ShapeDrag {
    start: Point,
    current: Point,
    points: Vec<Point>,
}

/// 放大镜的布局、采样区域与颜色标签。
struct MagnifierLayout {
    /// 遮罩客户区左上角。
    x: i32,
    y: i32,
    /// 整个放大镜边长与每个源像素的边长。
    side: i32,
    cell: i32,
    /// 采样区域左上角（冻结帧坐标）。
    sx: i32,
    sy: i32,
    /// 光标像素在采样区域中的格坐标。
    center: (i32, i32),
    scale: f32,
    /// 所在显示器的客户区范围（用于夹紧标签）。
    bounds: RectI,
    hex: String,
}

/// 文字输入框的移动/缩放拖拽，坐标为遮罩客户区。
#[derive(Clone, Copy)]
enum TextDrag {
    Move {
        start: (i32, i32),
        origin: (i32, i32),
    },
    Resize {
        start: (i32, i32),
        origin: (i32, i32),
    },
}

/// 正在进行的鼠标拖拽：标注拖拽与文字框拖拽互斥。
enum Drag {
    Shape(ShapeDrag),
    Text(TextDrag),
}

/// 遮罩会用到的系统鼠标指针形状。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pointer {
    Cross,
    Arrow,
    SizeNwse,
    SizeNesw,
    SizeNs,
    SizeWe,
    SizeAll,
}

impl Pointer {
    /// 加载对应的系统光标句柄；系统内部共享，无需释放。
    fn handle(self) -> HCURSOR {
        let id = match self {
            Self::Cross => IDC_CROSS,
            Self::Arrow => IDC_ARROW,
            Self::SizeNwse => IDC_SIZENWSE,
            Self::SizeNesw => IDC_SIZENESW,
            Self::SizeNs => IDC_SIZENS,
            Self::SizeWe => IDC_SIZEWE,
            Self::SizeAll => IDC_SIZEALL,
        };
        unsafe { LoadCursorW(None, id).unwrap_or(HCURSOR(null_mut())) }
    }
}

/// 遮罩窗口的运行时状态与 GDI 资源。
struct Overlay {
    hwnd: HWND,
    area: VirtualScreen,
    /// 各显示器的矩形与 DPI，创建时快照一次。
    monitors: Vec<MonitorInfo>,
    /// 提示标签所在显示器（鼠标起始位置）。
    hint_monitor: VirtualScreen,
    allow_pin: bool,
    allow_long: bool,
    window: Option<RectI>,
    frame: Frame,
    dim: Dib,
    composed: Dib,
    document: Option<Document>,
    selection: SelectionState,
    tool: Tool,
    color: u32,
    width: f32,
    highlight_alpha: u8,
    arrow_filled: bool,
    text_background: u32,
    drag: Option<Drag>,
    text_editor: Option<TextEditor>,
    /// 正在编辑的已有文字标注序号。
    editing_text: Option<usize>,
    /// 输入框是否为“精确选区 x,y,w,h”。
    region_editor: bool,
    /// 打开文字输入框时的缩放系数。
    text_scale: f32,
    toolbar: Option<Toolbar>,
    toolbar_hover: Option<ToolbarAction>,
    tooltip_action: Option<ToolbarAction>,
    result: Option<OverlayResult>,
    pointer: Pointer,
    /// 每个显示器 DPI 对应的界面字体。
    fonts: Vec<(f32, HFONT)>,
    accent: HBRUSH,
    white: HBRUSH,
    dark: HBRUSH,
    ui_scale: f32,
    started: Instant,
    first_paint_ms: Option<f64>,
    paints: u32,
    paint_total_ms: f64,
    cursor: (i32, i32),
    previous_foreground: HWND,
    /// 上一帧是否绘制了放大镜，用于离开热区时擦除。
    magnifier_on: bool,
    /// 刚复制的颜色（短暂显示在放大镜标签里）。
    copied_color: Option<String>,
}

impl Overlay {
    /// 整个虚拟屏幕的矩形（屏幕坐标）。
    fn area_rect(&self) -> RectI {
        RectI::new(self.area.x, self.area.y, self.area.width, self.area.height)
    }

    /// 屏幕坐标矩形转遮罩客户区坐标。
    fn to_local(&self, rect: RectI) -> RectI {
        RectI::new(
            rect.x - self.area.x,
            rect.y - self.area.y,
            rect.width,
            rect.height,
        )
    }

    /// 遮罩客户区矩形转屏幕坐标。
    fn to_screen(&self, rect: RectI) -> RectI {
        RectI::new(
            rect.x + self.area.x,
            rect.y + self.area.y,
            rect.width,
            rect.height,
        )
    }

    /// 屏幕坐标处显示器的缩放系数。
    fn scale_at(&self, x: i32, y: i32) -> f32 {
        self.monitors
            .iter()
            .find(|monitor| inside(monitor.rect.as_rect(), (x, y)))
            .map(|monitor| scale_from_dpi(monitor.dpi_x.max(monitor.dpi_y)))
            .unwrap_or(self.ui_scale)
    }

    /// 矩形归属的显示器（重叠面积最大者）及其缩放系数。
    fn host_of(&self, rect: RectI) -> (VirtualScreen, f32) {
        largest_overlap_monitor(&self.monitors, rect)
            .map(|monitor| {
                (
                    monitor.rect,
                    scale_from_dpi(monitor.dpi_x.max(monitor.dpi_y)),
                )
            })
            .unwrap_or((self.area, self.ui_scale))
    }

    /// 取与缩放系数最接近的界面字体。
    fn font_for(&self, scale: f32) -> HFONT {
        self.fonts
            .iter()
            .min_by(|(left, _), (right, _)| {
                (left - scale)
                    .abs()
                    .partial_cmp(&(right - scale).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(_, font)| *font)
            .unwrap_or(HFONT(null_mut()))
    }

    /// 文档中是否已有标注。
    fn has_shapes(&self) -> bool {
        self.document
            .as_ref()
            .map(|document| document.has_shapes())
            .unwrap_or(false)
    }

    /// 按当前选区创建或复用标注文档；已有标注时不重建。
    fn setup_document(&mut self) -> Result<()> {
        let Some(rect) = self.selection.rect() else {
            self.document = None;
            return Ok(());
        };

        let same = self
            .document
            .as_ref()
            .map(|document| {
                document.width() == rect.width as u32
                    && document.height() == rect.height as u32
                    && document.origin() == (rect.x, rect.y)
            })
            .unwrap_or(false);
        if same {
            return Ok(());
        }
        if self.has_shapes() {
            return Ok(());
        }
        self.document = Some(Document::from_frame(&self.frame, rect)?);
        Ok(())
    }

    /// 把冻结帧中选区像素直接拷入合成缓冲，不重建文档。
    fn copy_frame_region(&mut self, current: RectI) {
        let area_width = self.area.width as usize;
        let area_height = self.area.height as usize;
        let x = (current.x - self.area.x) as usize;
        let y = (current.y - self.area.y) as usize;
        let width = current.width as usize;
        let height = current.height as usize;
        if width == 0 || height == 0 || x + width > area_width || y + height > area_height {
            return;
        }

        let frame = &self.frame.bgra;
        let composed = self.composed.pixels_mut();
        if frame.len() != composed.len() {
            return;
        }

        let row_bytes = width * 4;
        for row in 0..height {
            let offset = ((y + row) * area_width + x) * 4;
            composed[offset..offset + row_bytes]
                .copy_from_slice(&frame[offset..offset + row_bytes]);
        }
    }

    /// 按已确认的选区、工具与撤销状态重排工具栏。
    fn refresh_toolbar(&mut self) {
        let mut toolbar = None;
        if let Some(rect) = self.selection.confirmed_rect() {
            let (host, scale) = self.host_of(rect);
            let state = ToolbarState {
                tool: self.tool,
                color: self.color,
                width: self.width,
                can_undo: self
                    .document
                    .as_ref()
                    .map(|document| document.can_undo())
                    .unwrap_or(false),
                can_redo: self
                    .document
                    .as_ref()
                    .map(|document| document.can_redo())
                    .unwrap_or(false),
                can_pin: self.allow_pin,
                can_long: self.allow_long && !self.has_shapes(),
                can_window: self.window.is_some() && !self.has_shapes(),
                can_region: !self.has_shapes(),
                arrow_filled: self.arrow_filled,
                text_background: self.text_background != 0,
            };
            toolbar = Some(Toolbar::layout(rect, host, scale, &state));
            if let Some(layout) = toolbar.as_mut() {
                // 布局按所属屏幕的局部坐标计算，这里换回遮罩客户区坐标。
                layout.translate(host.x - self.area.x, host.y - self.area.y);
            }
        }
        self.toolbar = toolbar;
        self.toolbar_hover = None;
    }

    /// 按选区导出图像；无选区时导出整个虚拟屏幕。
    fn export_image(&self) -> Option<Frame> {
        let selection = self.selection.rect();
        let rect = selection.unwrap_or_else(|| self.area_rect());
        match (&self.document, selection) {
            (Some(document), Some(_)) => Some(document.export_frame((rect.x, rect.y))),
            _ => match self.frame.crop(rect) {
                Ok(image) => Some(image),
                Err(error) => {
                    ::log::error!("导出失败: {error}");
                    None
                }
            },
        }
    }

    /// 确认当前结果并关闭遮罩。
    fn confirm(&mut self, action: OutputAction) {
        if self.result.is_some() {
            return;
        }
        self.close_text_editor();

        let selection = self.selection.rect();
        let rect = selection.unwrap_or_else(|| self.area_rect());
        ::log::debug!(
            "confirm rect={rect:?} has_document={}",
            self.document.is_some()
        );
        let Some(image) = self.export_image() else {
            self.cancel();
            return;
        };
        self.finish(OverlayResult::Confirmed {
            image,
            rect,
            action,
        });
    }

    /// 将当前图像作为贴图返回。
    fn pin_image(&mut self) {
        if self.result.is_some() {
            return;
        }
        self.close_text_editor();
        let Some(image) = self.export_image() else {
            self.cancel();
            return;
        };
        self.finish(OverlayResult::Pinned { image });
    }

    /// 结束遮罩并让调用方进入长截图采集流程。
    fn long_shot(&mut self) {
        if self.result.is_some() {
            return;
        }
        self.close_text_editor();
        let Some(rect) = self.selection.confirmed_rect() else {
            return;
        };
        self.finish(OverlayResult::LongShot { rect });
    }

    /// 取消并关闭遮罩。
    fn cancel(&mut self) {
        self.close_text_editor();
        self.finish(OverlayResult::Cancelled);
    }

    /// 记录结果、销毁窗口并结束消息循环。
    fn finish(&mut self, result: OverlayResult) {
        if self.result.is_some() {
            return;
        }
        if let Some(editor) = self.text_editor.take() {
            drop(editor);
        }
        self.result = Some(result);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SCRIPT);
            let _ = DestroyWindow(self.hwnd);
            let _ = PostThreadMessageW(GetCurrentThreadId(), WM_FINISHED, WPARAM(0), LPARAM(0));
        }
    }

    /// 关闭文字输入框并把焦点交回遮罩。
    fn close_text_editor(&mut self) {
        self.clear_text_drag();
        if let Some(editor) = self.text_editor.take() {
            drop(editor);
            unsafe {
                let _ = SetFocus(Some(self.hwnd));
            }
        }
    }

    /// 清除文字框拖拽状态，保留标注拖拽。
    fn clear_text_drag(&mut self) {
        if matches!(self.drag, Some(Drag::Text(_))) {
            self.drag = None;
        }
    }

    /// 打开“精确选区”输入框，内容为 x,y,w,h。
    fn open_region_editor(&mut self) {
        if self.text_editor.is_some() {
            return;
        }
        let rect = self
            .selection
            .rect()
            .unwrap_or_else(|| RectI::new(self.area.x + 8, self.area.y + 8, 400, 300));
        self.compose();
        let scale = self.ui_scale.max(1.0);
        match TextEditor::open(
            self.hwnd,
            (24, 24),
            (0, 0),
            scale,
            14.0 * scale,
            &self.composed,
        ) {
            Ok(editor) => {
                let initial = format!("{},{},{},{}", rect.x, rect.y, rect.width, rect.height);
                let wide = crate::ui::kit::text::wide(&initial);
                unsafe {
                    let _ = SetWindowTextW(editor.hwnd, PCWSTR(wide.as_ptr()));
                }
                self.text_editor = Some(editor);
                self.region_editor = true;
                self.tooltip_action = None;
                self.invalidate();
            }
            Err(error) => {
                ::log::warn!("region input open failed: {error}");
            }
        }
    }

    /// 关闭输入框，并把非空文字提交为标注。
    fn commit_text(&mut self) {
        // 步骤 1：读取文字、锚点与宽度后销毁输入框。
        self.clear_text_drag();
        let Some(editor) = self.text_editor.take() else {
            return;
        };
        let text = editor.text();
        let position = editor.doc_position;
        let (editor_width, _) = editor.size();
        drop(editor);
        let region_mode = std::mem::take(&mut self.region_editor);

        // 步骤 2：精确选区模式只更新选区，不生成文字标注。
        if region_mode {
            if let Some(rect) = parse_region_text(&text, self.area) {
                self.selection.set_selection(rect);
                let _ = self.setup_document();
            }
            unsafe {
                let _ = SetFocus(Some(self.hwnd));
            }
            self.refresh_toolbar();
            self.invalidate();
            return;
        }

        // 步骤 3：双击已有文字时替换原标注，而不是新增一个。
        let editing_text = self.editing_text.take();
        if let Some(index) = editing_text {
            if let Some(document) = self.document.as_mut() {
                let _ = document.replace_text(index, text, self.text_background);
            }
            unsafe {
                let _ = SetFocus(Some(self.hwnd));
            }
            self.refresh_toolbar();
            self.invalidate();
            return;
        }

        // 步骤 4：非空文字转为文档坐标下的标注，并恢复遮罩焦点。
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let max_width = self
                .selection
                .rect()
                .map(|rect| (rect.width - position.0).clamp(40, editor_width) as f32)
                .unwrap_or(editor_width as f32);
            let shape = Shape::new(
                ShapeKind::Text {
                    pos: (position.0, position.1),
                    text,
                    size: 24.0 * (self.width / 4.0).clamp(0.75, 2.0) * self.text_scale.max(1.0),
                    max_width,
                    background: self.text_background,
                },
                self.color,
                self.width,
            );
            if let Some(document) = self.document.as_mut()
                && let Err(error) = document.add(shape)
            {
                ::log::error!("添加文字失败: {error}");
            }
        }

        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        self.refresh_toolbar();
        self.invalidate();
    }

    /// 放弃当前文字输入并关闭输入框。
    fn cancel_text(&mut self) {
        self.region_editor = false;
        self.editing_text = None;
        self.close_text_editor();
        self.invalidate();
    }

    /// 双击已有文字：打开输入框并预填旧内容。
    fn on_double_click(&mut self, screen: (i32, i32)) {
        if self.text_editor.is_some() || self.tool != Tool::Select {
            return;
        }
        let Some(point) = self.doc_point(screen) else {
            return;
        };
        let Some((index, pos, text)) = self.document.as_ref().and_then(|document| {
            document.text_at(point).and_then(|index| {
                document
                    .text_edit_data(index)
                    .map(|(pos, text, _)| (index, pos, text))
            })
        }) else {
            return;
        };
        let Some(selection) = self.selection.rect() else {
            return;
        };
        let client = (
            selection.x - self.area.x + pos.0,
            selection.y - self.area.y + pos.1,
        );
        let scale = self.scale_at(screen.0, screen.1);
        self.compose();
        let font_size = 24.0 * (self.width / 4.0).clamp(0.75, 2.0) * scale;
        match TextEditor::open(self.hwnd, client, pos, scale, font_size, &self.composed) {
            Ok(editor) => {
                let wide = crate::ui::kit::text::wide(&text);
                unsafe {
                    let _ = SetWindowTextW(editor.hwnd, PCWSTR(wide.as_ptr()));
                }
                self.text_editor = Some(editor);
                self.editing_text = Some(index);
                self.text_scale = scale;
                self.tooltip_action = None;
                self.invalidate();
            }
            Err(error) => ::log::warn!("edit text input failed: {error}"),
        }
    }

    /// 将背景、选区、预览与界面合成到后备 DIB。
    fn compose(&mut self) {
        unsafe {
            // 步骤 1：铺压暗的全屏背景。
            let hdc = self.composed.dc;
            let _ = BitBlt(
                hdc,
                0,
                0,
                self.area.width,
                self.area.height,
                Some(self.dim.dc),
                0,
                0,
                SRCCOPY,
            );

            // 步骤 2：无选区时只绘制操作提示与放大镜。
            let Some(current) = self.selection.current_rect() else {
                self.draw_hint(hdc);
                self.magnifier_on = self.magnifier_should_show();
                if self.magnifier_on {
                    self.draw_magnifier(hdc);
                }
                return;
            };
            let local = self.to_local(current);

            // 步骤 3：贴入选区亮区；有标注时用文档表面，拖动/缩放时无需重建文档。
            let mut blitted_from_document = false;
            if self.has_shapes()
                && let Some(document) = &self.document
                && document.origin() == (current.x, current.y)
                && document.width() == current.width as u32
                && document.height() == current.height as u32
            {
                let _ = BitBlt(
                    hdc,
                    local.x,
                    local.y,
                    current.width,
                    current.height,
                    Some(document.surface().dc),
                    0,
                    0,
                    SRCCOPY,
                );
                blitted_from_document = true;
            }
            if !blitted_from_document {
                self.copy_frame_region(current);
            }

            // 步骤 4：叠加正在拖拽的标注预览。
            if let Some(Drag::Shape(drag)) = &self.drag
                && let Some(shape) = self.preview_shape(drag)
            {
                match &shape.kind {
                    ShapeKind::Mosaic { .. } => {
                        let outline = Shape::new(
                            ShapeKind::Rect {
                                a: drag.start,
                                b: drag.current,
                            },
                            0xFFFF_FFFF,
                            self.width.max(1.0),
                        );
                        let _ = render::draw_vector(hdc, &outline, (local.x, local.y));
                    }
                    _ => {
                        let _ = render::draw_vector(hdc, &shape, (local.x, local.y));
                    }
                }
            }

            // 步骤 5：绘制选区边框、工具栏、提示与文字输入框。
            self.draw_chrome(hdc, current);
            if let Some(toolbar) = &self.toolbar {
                let font = self.font_for(toolbar.scale());
                toolbar.paint(hdc, font, self.toolbar_hover);
            }
            self.draw_tooltip(hdc);
            self.draw_text_frame(hdc);
            self.magnifier_on = self.magnifier_should_show();
            if self.magnifier_on {
                self.draw_magnifier(hdc);
            }
        }
    }

    /// 响应 WM_PAINT：合成后一次 BitBlt 上屏。
    fn paint(&mut self) {
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut paint);
            if hdc.0.is_null() {
                return;
            }
            let started = Instant::now();

            // 步骤 1：合成完整画面到后备 DIB。
            self.compose();
            // 步骤 2：一次 BitBlt 上屏，避免逐层绘制闪烁。
            let _ = BitBlt(
                hdc,
                0,
                0,
                self.area.width,
                self.area.height,
                Some(self.composed.dc),
                0,
                0,
                SRCCOPY,
            );

            let _ = EndPaint(self.hwnd, &paint);

            // 步骤 3：记录首帧与平均绘制耗时。
            self.paints += 1;
            self.paint_total_ms += started.elapsed().as_secs_f64() * 1000.0;
            if self.first_paint_ms.is_none() {
                self.first_paint_ms = Some(self.started.elapsed().as_secs_f64() * 1000.0);
                ::log::info!(
                    "overlay first paint in {:.1} ms",
                    self.first_paint_ms.unwrap_or(0.0)
                );
            }
        }
    }

    /// 绘制选区边框、控制点与尺寸标签。
    unsafe fn draw_chrome(&self, hdc: windows::Win32::Graphics::Gdi::HDC, rect: RectI) {
        unsafe {
            let local = self.to_local(rect);
            let (host, scale) = self.host_of(rect);
            let thickness = ((2.0 * scale).round() as i32).max(1);

            fill(hdc, local.x, local.y, local.width, thickness, self.accent);
            fill(
                hdc,
                local.x,
                local.y + local.height - thickness,
                local.width,
                thickness,
                self.accent,
            );
            fill(hdc, local.x, local.y, thickness, local.height, self.accent);
            fill(
                hdc,
                local.x + local.width - thickness,
                local.y,
                thickness,
                local.height,
                self.accent,
            );

            if !self.has_shapes() {
                let half = ((3.5 * scale).round() as i32).max(2);
                for handle in Handle::ALL {
                    let (x, y) = handle.position(rect);
                    let (x, y) = (x - self.area.x, y - self.area.y);
                    let handle_rect = windows::Win32::Foundation::RECT {
                        left: x - half,
                        top: y - half,
                        right: x + half,
                        bottom: y + half,
                    };
                    let _ = FillRect(hdc, &handle_rect, self.white);
                    let _ = FrameRect(hdc, &handle_rect, self.accent);
                }
            }

            let label = format!("{} × {}", rect.width, rect.height);
            let center_x = local.x + local.width / 2;
            let label_y = if local.y > (40.0 * scale) as i32 {
                local.y - ((18.0 * scale) as i32)
            } else {
                local.y + local.height + ((18.0 * scale) as i32)
            };
            let bounds = self.to_local(host.as_rect());
            self.draw_chip(hdc, &label, center_x, label_y, scale, bounds);
        }
    }

    /// 绘制空选区时的操作提示：贴在鼠标起始所在显示器的顶部中间。
    unsafe fn draw_hint(&self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        unsafe {
            let host = self.hint_monitor;
            let center = (host.x + host.width / 2, host.y + host.height / 2);
            let scale = self.scale_at(center.0, center.1);
            let center_x = center.0 - self.area.x;
            let y = host.y + ((30.0 * scale) as i32).max(20) - self.area.y;
            let bounds = self.to_local(host.as_rect());
            self.draw_chip(
                hdc,
                "拖拽选择区域    Enter 复制    Esc 取消",
                center_x,
                y,
                scale,
                bounds,
            );
        }
    }

    /// 在指定中心绘制带背景的提示文字，并夹在 `bounds` 内。
    unsafe fn draw_chip(
        &self,
        hdc: windows::Win32::Graphics::Gdi::HDC,
        text: &str,
        center_x: i32,
        center_y: i32,
        scale: f32,
        bounds: RectI,
    ) {
        unsafe {
            let font = self.font_for(scale);
            let (text_width, text_height) = kit_text::text_size(hdc, text, font);
            let padding_x = (10.0 * scale) as i32;
            let padding_y = (5.0 * scale) as i32;
            let width = text_width + padding_x * 2;
            let height = text_height + padding_y * 2;
            let left = (center_x - width / 2)
                .clamp(bounds.x, (bounds.x + bounds.width - width).max(bounds.x));
            let top = (center_y - height / 2)
                .clamp(bounds.y, (bounds.y + bounds.height - height).max(bounds.y));

            let rect = windows::Win32::Foundation::RECT {
                left,
                top,
                right: left + width,
                bottom: top + height,
            };
            let _ = FillRect(hdc, &rect, self.dark);
            let _ = FrameRect(hdc, &rect, self.accent);
            let mut text_rect = rect;
            kit_text::draw_text_centered(
                hdc,
                text,
                &mut text_rect,
                font,
                crate::ui::kit::theme::OVERLAY_WHITE,
            );
        }
    }

    /// 绘制工具栏悬停提示。
    unsafe fn draw_tooltip(&self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        let Some(action) = self.tooltip_action else {
            return;
        };
        let Some(toolbar) = &self.toolbar else {
            return;
        };
        let text = tooltip_text(action, self.tool);
        if text.is_empty() {
            return;
        }

        unsafe {
            let scale = toolbar.scale();
            let font = self.font_for(scale);
            let (text_width, text_height) = kit_text::text_size(hdc, &text, font);
            let padding_x = (9.0 * scale).round() as i32;
            let padding_y = (4.0 * scale).round() as i32;
            let width = text_width + padding_x * 2;
            let height = text_height + padding_y * 2;

            let bounds = self.to_local(self.host_of(self.to_screen(toolbar.rect)).0.as_rect());
            let margin = (4.0 * scale).round() as i32;
            let gap = (6.0 * scale).round() as i32;
            let mut x = toolbar.rect.x + (toolbar.rect.width - width) / 2;
            let mut y = toolbar.rect.y + toolbar.rect.height + gap;
            if y + height > bounds.y + bounds.height - margin {
                y = toolbar.rect.y - height - gap;
            }
            x = x.clamp(
                bounds.x + margin,
                (bounds.x + bounds.width - width - margin).max(bounds.x + margin),
            );
            y = y.clamp(
                bounds.y + margin,
                (bounds.y + bounds.height - height - margin).max(bounds.y + margin),
            );

            let rect = windows::Win32::Foundation::RECT {
                left: x,
                top: y,
                right: x + width,
                bottom: y + height,
            };
            let _ = FillRect(hdc, &rect, self.dark);
            let _ = FrameRect(hdc, &rect, self.accent);
            let mut text_rect = rect;
            kit_text::draw_text_centered(
                hdc,
                &text,
                &mut text_rect,
                font,
                crate::ui::kit::theme::OVERLAY_WHITE,
            );
        }
    }

    /// 绘制文字输入框边框、四角与缩放手柄。
    unsafe fn draw_text_frame(&self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        let Some(editor) = &self.text_editor else {
            return;
        };
        let rect = editor.client_rect();
        let frame = RectI::new(rect.x - 4, rect.y - 4, rect.width + 8, rect.height + 8);
        let frame_rect = windows::Win32::Foundation::RECT {
            left: frame.x,
            top: frame.y,
            right: frame.x + frame.width,
            bottom: frame.y + frame.height,
        };
        unsafe {
            let _ = FrameRect(hdc, &frame_rect, self.accent);
            for (x, y) in [
                (frame.x, frame.y),
                (frame.x + frame.width - 5, frame.y),
                (frame.x, frame.y + frame.height - 5),
                (frame.x + frame.width - 5, frame.y + frame.height - 5),
            ] {
                let dot = windows::Win32::Foundation::RECT {
                    left: x,
                    top: y,
                    right: x + 5,
                    bottom: y + 5,
                };
                let _ = FillRect(hdc, &dot, self.white);
                let _ = FrameRect(hdc, &dot, self.accent);
            }
            let grip_rect = windows::Win32::Foundation::RECT {
                left: rect.x + rect.width + 2,
                top: rect.y + rect.height + 2,
                right: rect.x + rect.width + 14,
                bottom: rect.y + rect.height + 14,
            };
            let _ = FillRect(hdc, &grip_rect, self.white);
            let _ = FrameRect(hdc, &grip_rect, self.accent);
        }
    }

    /// 放大镜是否应显示：选区工具、未开始标注、不在工具栏/文字框上。
    fn magnifier_should_show(&self) -> bool {
        if self.text_editor.is_some() || self.has_shapes() || self.tool != Tool::Select {
            return false;
        }
        let client = (self.cursor.0 - self.area.x, self.cursor.1 - self.area.y);
        if !(0..self.area.width).contains(&client.0) || !(0..self.area.height).contains(&client.1) {
            return false;
        }
        let over_toolbar = self
            .toolbar
            .as_ref()
            .and_then(|toolbar| toolbar.hit(client.0, client.1))
            .is_some();
        if over_toolbar {
            return false;
        }
        if let Some(rect) = self.selection.rect() {
            if self.selection.is_active() {
                return true;
            }
            if inside(rect, self.cursor) {
                return SelectionState::handle_at(
                    rect,
                    self.cursor.0,
                    self.cursor.1,
                    HANDLE_HIT_TOLERANCE,
                )
                .is_some();
            }
        }
        true
    }

    /// 计算放大镜位置、采样区域与中心颜色。
    fn magnifier_layout(&self) -> Option<MagnifierLayout> {
        let scale = self.scale_at(self.cursor.0, self.cursor.1);
        let cell = (MAGNIFIER_ZOOM * scale).round().max(3.0) as i32;
        let side = cell * MAGNIFIER_SAMPLES;
        let client = (self.cursor.0 - self.area.x, self.cursor.1 - self.area.y);
        let (host, _) = self.host_of(RectI::new(self.cursor.0, self.cursor.1, 1, 1));
        let bounds = self.to_local(host.as_rect());
        let gap = (16.0 * scale).round() as i32;
        let (x, y) = magnifier_origin(client, side, bounds, gap);

        let frame_width = self.frame.width as i32;
        let frame_height = self.frame.height as i32;
        let frame_x = self.cursor.0 - self.frame.origin.0;
        let frame_y = self.cursor.1 - self.frame.origin.1;
        let max_sx = (frame_width - MAGNIFIER_SAMPLES).max(0);
        let max_sy = (frame_height - MAGNIFIER_SAMPLES).max(0);
        let sx = (frame_x - MAGNIFIER_SAMPLES / 2).clamp(0, max_sx);
        let sy = (frame_y - MAGNIFIER_SAMPLES / 2).clamp(0, max_sy);
        let center = (
            (frame_x - sx).clamp(0, MAGNIFIER_SAMPLES - 1),
            (frame_y - sy).clamp(0, MAGNIFIER_SAMPLES - 1),
        );

        Some(MagnifierLayout {
            x,
            y,
            side,
            cell,
            sx,
            sy,
            center,
            scale,
            bounds,
            hex: pixel_hex(&self.frame, self.cursor.0, self.cursor.1)
                .unwrap_or_else(|| "#000000".to_string()),
        })
    }

    /// 绘制放大镜：采样像素、边框、十字线与颜色标签。
    fn draw_magnifier(&mut self, hdc: HDC) {
        let Some(layout) = self.magnifier_layout() else {
            return;
        };
        let composed_width = self.composed.width as usize;
        {
            let frame = &self.frame;
            let composed = self.composed.pixels_mut();
            fill_magnifier(frame, composed, composed_width, &layout);
        }

        let scale = layout.scale;
        let thickness = (2.0 * scale).round().max(1.0) as i32;
        let shadow = (3.0 * scale).round().max(2.0) as i32;
        unsafe {
            fill(hdc, layout.x, layout.y, layout.side, thickness, self.accent);
            fill(
                hdc,
                layout.x,
                layout.y + layout.side - thickness,
                layout.side,
                thickness,
                self.accent,
            );
            fill(hdc, layout.x, layout.y, thickness, layout.side, self.accent);
            fill(
                hdc,
                layout.x + layout.side - thickness,
                layout.y,
                thickness,
                layout.side,
                self.accent,
            );

            let center_x = layout.x + layout.center.0 * layout.cell + layout.cell / 2;
            let center_y = layout.y + layout.center.1 * layout.cell + layout.cell / 2;
            fill(
                hdc,
                layout.x,
                center_y - shadow / 2,
                layout.side,
                shadow,
                self.dark,
            );
            fill(hdc, layout.x, center_y, layout.side, 1, self.white);
            fill(
                hdc,
                center_x - shadow / 2,
                layout.y,
                shadow,
                layout.side,
                self.dark,
            );
            fill(hdc, center_x, layout.y, 1, layout.side, self.white);

            let cell_rect = windows::Win32::Foundation::RECT {
                left: layout.x + layout.center.0 * layout.cell,
                top: layout.y + layout.center.1 * layout.cell,
                right: layout.x + (layout.center.0 + 1) * layout.cell,
                bottom: layout.y + (layout.center.1 + 1) * layout.cell,
            };
            let _ = FrameRect(hdc, &cell_rect, self.accent);
        }

        let text = match &self.copied_color {
            Some(hex) => format!("已复制 {hex}"),
            None => layout.hex.clone(),
        };
        let font = self.font_for(scale);
        let (_, text_height) = unsafe { kit_text::text_size(hdc, &text, font) };
        let chip_height = text_height + 2 * ((5.0 * scale) as i32);
        let label_gap = (6.0 * scale).round() as i32;
        let below = layout.y + layout.side + label_gap + chip_height / 2;
        let center_y = if below + chip_height / 2 <= layout.bounds.y + layout.bounds.height {
            below
        } else {
            (layout.y - label_gap - chip_height / 2).max(layout.bounds.y + chip_height / 2)
        };
        unsafe {
            self.draw_chip(
                hdc,
                &text,
                layout.x + layout.side / 2,
                center_y,
                scale,
                layout.bounds,
            );
        }
    }

    /// 复制光标下的颜色值（`C`）。
    fn copy_cursor_color(&mut self) {
        if !self.magnifier_should_show() {
            return;
        }
        let Some(hex) = pixel_hex(&self.frame, self.cursor.0, self.cursor.1) else {
            return;
        };
        match clipboard::put_text(&hex) {
            Ok(()) => {
                ::log::info!("copied color {hex}");
                self.copied_color = Some(hex);
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_COPY, 1200, None);
                }
                self.invalidate();
            }
            Err(error) => ::log::warn!("复制颜色失败: {error}"),
        }
    }

    /// 鼠标客户区坐标转屏幕坐标。
    fn screen_point(&self, lparam: LPARAM) -> (i32, i32) {
        (
            loword(lparam.0) + self.area.x,
            hiword(lparam.0) + self.area.y,
        )
    }

    /// 屏幕坐标转文档局部坐标。
    fn doc_point(&self, screen: (i32, i32)) -> Option<Point> {
        let rect = self.selection.rect()?;
        Some((screen.0 - rect.x, screen.1 - rect.y))
    }

    /// 根据当前拖拽与工具生成预览标注。
    fn preview_shape(&self, drag: &ShapeDrag) -> Option<Shape> {
        let moved =
            (drag.current.0 - drag.start.0).abs() + (drag.current.1 - drag.start.1).abs() >= 2;

        let kind = match self.tool {
            Tool::Pen => {
                if drag.points.len() >= 2 {
                    Some(ShapeKind::Pen {
                        points: drag.points.clone(),
                    })
                } else {
                    None
                }
            }
            Tool::Highlight => {
                if drag.points.len() >= 2 {
                    Some(ShapeKind::Highlight {
                        points: drag.points.clone(),
                    })
                } else {
                    None
                }
            }
            Tool::Line if moved => Some(ShapeKind::Line {
                a: drag.start,
                b: drag.current,
            }),
            Tool::Arrow if moved => Some(ShapeKind::Arrow {
                a: drag.start,
                b: drag.current,
                filled: self.arrow_filled,
            }),
            Tool::Rect if moved => Some(ShapeKind::Rect {
                a: drag.start,
                b: drag.current,
            }),
            Tool::Ellipse if moved => Some(ShapeKind::Ellipse {
                a: drag.start,
                b: drag.current,
            }),
            Tool::Mosaic if moved => Some(ShapeKind::Mosaic {
                a: drag.start,
                b: drag.current,
                block: (self.width * 2.0).round().max(4.0) as u32,
            }),
            Tool::Step => Some(ShapeKind::Step {
                center: drag.current,
                index: self
                    .document
                    .as_ref()
                    .map(|document| document.next_step_index())
                    .unwrap_or(1),
            }),
            _ => None,
        }?;

        let width = match self.tool {
            Tool::Highlight => self.width * 4.0,
            Tool::Mosaic => 1.0,
            _ => self.width,
        };
        let color = if matches!(self.tool, Tool::Highlight) {
            (self.color & 0x00FF_FFFF) | ((self.highlight_alpha as u32) << 24)
        } else {
            self.color
        };
        Some(Shape::new(kind, color, width))
    }

    /// 在文档坐标开始标注拖拽；文字工具改为打开输入框。
    fn start_drag(&mut self, screen: (i32, i32)) {
        let Some(position) = self.doc_point(screen) else {
            return;
        };

        if self.tool == Tool::Text {
            let client = (screen.0 - self.area.x, screen.1 - self.area.y);
            let scale = self.scale_at(screen.0, screen.1);
            self.text_scale = scale;
            // 步骤 1：文字工具先合成当前画面，作为透明输入框的背景。
            self.compose();
            match TextEditor::open(
                self.hwnd,
                client,
                position,
                scale,
                24.0 * (self.width / 4.0).clamp(0.75, 2.0) * scale,
                &self.composed,
            ) {
                Ok(editor) => {
                    let edit_hwnd = editor.hwnd;
                    self.text_editor = Some(editor);
                    // 步骤 2：把键盘焦点交给 EDIT，后续输入由其处理。
                    unsafe {
                        let _ = SetFocus(Some(edit_hwnd));
                    }
                }
                Err(error) => {
                    ::log::error!("创建文字输入框失败: {error}");
                }
            }
            return;
        }

        self.drag = Some(Drag::Shape(ShapeDrag {
            start: position,
            current: position,
            points: vec![position],
        }));
        ::log::debug!("start drag tool={:?} at {position:?}", self.tool);
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate();
    }

    /// 更新拖拽终点及画笔采样点。
    fn update_drag(&mut self, screen: (i32, i32)) {
        let Some(rect) = self.selection.rect() else {
            return;
        };
        let Some(Drag::Shape(drag)) = self.drag.as_mut() else {
            return;
        };

        drag.current = (screen.0 - rect.x, screen.1 - rect.y);
        if matches!(self.tool, Tool::Pen | Tool::Highlight) {
            let should_push = drag
                .points
                .last()
                .map(|last| (last.0 - drag.current.0).abs() + (last.1 - drag.current.1).abs() >= 2)
                .unwrap_or(true);
            if should_push {
                drag.points.push(drag.current);
            }
        }
    }

    /// 结束拖拽并把预览标注提交到文档。
    fn finish_drag(&mut self) {
        let Some(Drag::Shape(drag)) = self.drag.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }

        if let Some(shape) = self.preview_shape(&drag)
            && let Some(document) = self.document.as_mut()
            && let Err(error) = document.add(shape)
        {
            ::log::error!("添加标注失败: {error}");
        }
        ::log::debug!("finish drag tool={:?}", self.tool);

        self.refresh_toolbar();
        self.invalidate();
    }

    /// 执行工具栏动作并刷新界面。
    fn apply_action(&mut self, action: ToolbarAction) {
        match action {
            ToolbarAction::Tool(tool) => self.tool = tool,
            ToolbarAction::Color(color) => self.color = color,
            ToolbarAction::Width(delta) => {
                self.width = (self.width + delta as f32).clamp(1.0, 40.0);
            }
            ToolbarAction::Undo => {
                if let Some(document) = self.document.as_mut() {
                    document.undo();
                }
            }
            ToolbarAction::Redo => {
                if let Some(document) = self.document.as_mut() {
                    document.redo();
                }
            }
            ToolbarAction::HighlightAlpha => {
                self.highlight_alpha = match self.highlight_alpha {
                    0x40 => 0x80,
                    0x80 => 0xC0,
                    _ => 0x40,
                };
            }
            ToolbarAction::ArrowStyle => {
                self.arrow_filled = !self.arrow_filled;
            }
            ToolbarAction::TextBackground => {
                self.text_background = match self.text_background {
                    0 => 0xCC1E1E1E,
                    0xCC1E1E1E => 0xE6FFFFFF,
                    _ => 0,
                };
            }
            ToolbarAction::RegionInput => {
                self.open_region_editor();
                return;
            }
            ToolbarAction::Copy => {
                self.confirm(OutputAction::Copy);
                return;
            }
            ToolbarAction::Save => {
                self.confirm(OutputAction::Save);
                return;
            }
            ToolbarAction::Pin => {
                self.pin_image();
                return;
            }
            ToolbarAction::LongShot => {
                self.long_shot();
                return;
            }
            ToolbarAction::Window => {
                if let Some(rect) = self.window {
                    self.selection.set_selection(rect);
                    let _ = self.setup_document();
                    self.refresh_toolbar();
                    self.invalidate();
                }
                return;
            }
            ToolbarAction::Cancel => {
                self.cancel();
                return;
            }
            ToolbarAction::Noop => {}
        }

        self.refresh_toolbar();
        self.invalidate();
    }

    /// 处理左键按下：文字框操作、工具栏、选区与标注。
    fn on_mouse_down(&mut self, screen: (i32, i32)) {
        // 步骤 1：关闭提示，并优先处理文字框的缩放手柄或移动边框。
        self.tooltip_action = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TOOLTIP);
        }

        if let Some(editor) = &self.text_editor {
            let client = (screen.0 - self.area.x, screen.1 - self.area.y);
            let rect = editor.client_rect();
            let frame = RectI::new(rect.x - 4, rect.y - 4, rect.width + 8, rect.height + 8);
            let grip = RectI::new(rect.x + rect.width + 2, rect.y + rect.height + 2, 12, 12);
            if inside(grip, client) {
                self.drag = Some(Drag::Text(TextDrag::Resize {
                    start: client,
                    origin: (rect.width, rect.height),
                }));
                unsafe {
                    SetCapture(self.hwnd);
                }
                return;
            }
            if inside(frame, client) && !inside(rect, client) {
                self.drag = Some(Drag::Text(TextDrag::Move {
                    start: client,
                    origin: (rect.x, rect.y),
                }));
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            return;
        }
        ::log::debug!(
            "mouse down {screen:?} tool={:?} selection={:?} shapes={}",
            self.tool,
            self.selection.rect(),
            self.has_shapes()
        );

        // 步骤 2：命中工具栏则执行对应动作。
        let client = (screen.0 - self.area.x, screen.1 - self.area.y);
        let action = self
            .toolbar
            .as_ref()
            .and_then(|toolbar| toolbar.hit(client.0, client.1));
        if let Some(action) = action {
            ::log::debug!("toolbar action {action:?}");
            self.apply_action(action);
            return;
        }

        // 步骤 3：按命中位置开始标注、移动/缩放选区或重新框选。
        if let Some(rect) = self.selection.rect() {
            if inside(rect, screen) {
                if self.has_shapes() || self.tool != Tool::Select {
                    self.start_drag(screen);
                } else {
                    self.selection.begin(screen.0, screen.1, self.area);
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    self.refresh_toolbar();
                    self.invalidate();
                }
                return;
            }

            if !self.has_shapes() {
                self.selection.begin(screen.0, screen.1, self.area);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.refresh_toolbar();
                self.invalidate();
            }
            return;
        }

        self.selection.begin(screen.0, screen.1, self.area);
        unsafe {
            SetCapture(self.hwnd);
        }
        self.refresh_toolbar();
        self.invalidate();
    }

    /// 处理鼠标移动：拖拽、框选、工具栏悬停与光标。
    fn on_mouse_move(&mut self, screen: (i32, i32)) {
        self.cursor = screen;
        let mut needs_paint = false;

        // 步骤 1：文字框拖拽优先，处理移动或缩放。
        let text_drag = match &self.drag {
            Some(Drag::Text(drag)) => Some(*drag),
            _ => None,
        };
        if let Some(drag) = text_drag {
            let client = (screen.0 - self.area.x, screen.1 - self.area.y);
            let area = self.area;
            let scale = self.text_scale.max(1.0);
            if let Some(editor) = self.text_editor.as_mut() {
                match drag {
                    TextDrag::Move { start, origin } => {
                        let (width, height) = editor.size();
                        let x =
                            (origin.0 + client.0 - start.0).clamp(0, (area.width - width).max(0));
                        let y =
                            (origin.1 + client.1 - start.1).clamp(0, (area.height - height).max(0));
                        editor.move_to((x, y));
                    }
                    TextDrag::Resize { start, origin } => {
                        let (position_x, position_y) = editor.position();
                        let min_width = (120.0 * scale) as i32;
                        let min_height = (48.0 * scale) as i32;
                        let width = (origin.0 + client.0 - start.0)
                            .clamp(min_width, (area.width - position_x).max(min_width));
                        let height = (origin.1 + client.1 - start.1)
                            .clamp(min_height, (area.height - position_y).max(min_height));
                        editor.resize_to((width, height));
                    }
                }
            }
            self.invalidate();
            self.update_cursor();
            return;
        }

        // 步骤 2：更新标注拖拽或选区框选。
        if matches!(self.drag, Some(Drag::Shape(_))) {
            self.update_drag(screen);
            needs_paint = true;
        } else if self.selection.is_active() {
            self.selection.update(screen.0, screen.1, self.area);
            self.refresh_toolbar();
            needs_paint = true;
        }

        // 步骤 3：更新工具栏悬停状态与提示定时器。
        let client = (screen.0 - self.area.x, screen.1 - self.area.y);
        let hover = self
            .toolbar
            .as_ref()
            .and_then(|toolbar| toolbar.hit(client.0, client.1));
        if hover != self.toolbar_hover {
            self.toolbar_hover = hover;
            self.tooltip_action = None;
            needs_paint = true;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TOOLTIP);
                if hover.is_some() && !matches!(hover, Some(ToolbarAction::Noop)) {
                    SetTimer(Some(self.hwnd), TIMER_TOOLTIP, 600, None);
                }
            }
        }
        if needs_paint {
            self.invalidate();
        }

        // 步骤 4：按最新状态刷新光标，并让放大镜跟随鼠标。
        self.update_cursor();
        let show = self.magnifier_should_show();
        if show || self.magnifier_on {
            self.invalidate();
        }
        self.magnifier_on = show;
    }

    /// 处理左键释放：结束文字拖拽、标注或框选。
    fn on_mouse_up(&mut self, screen: (i32, i32)) {
        // 步骤 1：结束文字框拖拽，并把焦点还给 EDIT。
        if matches!(self.drag, Some(Drag::Text(_))) {
            self.drag = None;
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(editor) = &self.text_editor {
                unsafe {
                    let _ = SetFocus(Some(editor.hwnd));
                }
            }
            self.invalidate();
            return;
        }

        // 步骤 2：落下标注，或结束选区框选并创建文档。
        if matches!(self.drag, Some(Drag::Shape(_))) {
            self.update_drag(screen);
            self.finish_drag();
            return;
        }

        if self.selection.is_active() {
            self.selection.update(screen.0, screen.1, self.area);
            unsafe {
                let _ = ReleaseCapture();
            }
            let end = self.selection.end(self.area);
            ::log::debug!(
                "mouse up {screen:?} end={end:?} rect={:?}",
                self.selection.rect()
            );
            match end {
                EndResult::Cancelled => self.cancel(),
                _ => {
                    if let Err(error) = self.setup_document() {
                        ::log::error!("创建标注文档失败: {error}");
                    }
                    self.refresh_toolbar();
                    self.invalidate();
                }
            }
        }
    }

    /// 处理遮罩键盘快捷键。
    fn handle_key(&mut self, wparam: WPARAM) {
        // 步骤 1：文字输入期间按键归 EDIT，遮罩不处理。
        if self.text_editor.is_some() {
            return;
        }

        // 步骤 2：IME 的 VK_PROCESSKEY 用 ImmGetVirtualKey 还原真实按键。
        let mut key = wparam.0 as u16;
        if key == VK_PROCESSKEY.0 {
            key = unsafe { ImmGetVirtualKey(self.hwnd) } as u16;
        }
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        ::log::debug!("key down {key:#06x} ctrl={ctrl} shift={shift}");

        // 步骤 3：Ctrl 快捷键：确认、撤销/重做。
        if ctrl {
            match key {
                key if key == b'C' as u16 => self.confirm(OutputAction::Copy),
                key if key == b'S' as u16 => self.confirm(OutputAction::Save),
                key if key == b'Z' as u16 => {
                    if shift {
                        if let Some(document) = self.document.as_mut() {
                            document.redo();
                        }
                    } else if let Some(document) = self.document.as_mut() {
                        document.undo();
                    }
                    self.refresh_toolbar();
                    self.invalidate();
                }
                key if key == b'Y' as u16 => {
                    if let Some(document) = self.document.as_mut() {
                        document.redo();
                    }
                    self.refresh_toolbar();
                    self.invalidate();
                }
                _ => {}
            }
            return;
        }

        // 步骤 4：普通快捷键：取消、确认、取色、方向键、线宽与工具。
        match key {
            key if key == VK_ESCAPE.0 => self.cancel(),
            key if key == VK_RETURN.0 => self.confirm(OutputAction::Copy),
            key if key == b'C' as u16 => self.copy_cursor_color(),
            key if key == VK_LEFT.0 => self.nudge(-1, 0, shift),
            key if key == VK_RIGHT.0 => self.nudge(1, 0, shift),
            key if key == VK_UP.0 => self.nudge(0, -1, shift),
            key if key == VK_DOWN.0 => self.nudge(0, 1, shift),
            key if key == b'[' as u16 => {
                self.width = (self.width - 1.0).max(1.0);
                self.refresh_toolbar();
                self.invalidate();
            }
            key if key == b']' as u16 => {
                self.width = (self.width + 1.0).min(40.0);
                self.refresh_toolbar();
                self.invalidate();
            }
            key if TOOLS.iter().any(|tool| tool.shortcut() == key) => {
                if let Some(tool) = TOOLS.iter().find(|tool| tool.shortcut() == key) {
                    self.tool = *tool;
                    self.refresh_toolbar();
                    self.invalidate();
                }
            }
            _ => {}
        }
    }

    /// 方向键移动选区；resize 为 true 时缩放。
    fn nudge(&mut self, dx: i32, dy: i32, resize: bool) {
        if self.has_shapes() {
            return;
        }
        if resize {
            self.selection.resize_by(dx, dy, self.area);
        } else {
            self.selection.move_by(dx, dy, self.area);
        }
        let _ = self.setup_document();
        self.invalidate();
    }

    /// 按当前命中区域更新鼠标光标。
    fn update_cursor(&self) {
        let client = (self.cursor.0 - self.area.x, self.cursor.1 - self.area.y);

        if let Some(editor) = &self.text_editor {
            let rect = editor.client_rect();
            let frame = RectI::new(rect.x - 4, rect.y - 4, rect.width + 8, rect.height + 8);
            let grip = RectI::new(rect.x + rect.width + 2, rect.y + rect.height + 2, 12, 12);
            let pointer = if inside(grip, client) {
                Pointer::SizeNwse
            } else if inside(frame, client) && !inside(rect, client) {
                Pointer::SizeAll
            } else {
                Pointer::Arrow
            };
            self.set_pointer(pointer);
            return;
        }

        let over_toolbar = self
            .toolbar
            .as_ref()
            .map(|toolbar| toolbar.hit(client.0, client.1).is_some())
            .unwrap_or(false);

        let pointer = if over_toolbar {
            Pointer::Arrow
        } else {
            match self.selection.rect() {
                Some(rect) if !self.has_shapes() => {
                    let handle = self.selection.active_handle().or_else(|| {
                        SelectionState::handle_at(
                            rect,
                            self.cursor.0,
                            self.cursor.1,
                            HANDLE_HIT_TOLERANCE,
                        )
                    });
                    match handle {
                        Some(Handle::NorthWest | Handle::SouthEast) => Pointer::SizeNwse,
                        Some(Handle::NorthEast | Handle::SouthWest) => Pointer::SizeNesw,
                        Some(Handle::North | Handle::South) => Pointer::SizeNs,
                        Some(Handle::East | Handle::West) => Pointer::SizeWe,
                        None => {
                            if self.selection.is_moving()
                                || (self.tool == Tool::Select && inside(rect, self.cursor))
                            {
                                Pointer::SizeAll
                            } else {
                                Pointer::Cross
                            }
                        }
                    }
                }
                Some(rect) if self.has_shapes() => {
                    if inside(rect, self.cursor) {
                        Pointer::Cross
                    } else {
                        Pointer::Arrow
                    }
                }
                _ => Pointer::Cross,
            }
        };

        self.set_pointer(pointer);
    }

    /// 应用鼠标指针形状。
    fn set_pointer(&self, pointer: Pointer) {
        unsafe {
            let _ = SetCursor(Some(pointer.handle()));
        }
    }

    /// 请求重绘整个遮罩。
    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // 字体与画刷由 Overlay 持有，统一在此释放。
        unsafe {
            for (_, font) in &self.fonts {
                if !font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
            for brush in [self.accent, self.white, self.dark] {
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
        }
    }
}

/// 读取当前鼠标的屏幕坐标；失败时退回虚拟桌面左上角。
fn cursor_position() -> (i32, i32) {
    let mut point = POINT::default();
    unsafe {
        if GetCursorPos(&mut point).is_ok() {
            (point.x, point.y)
        } else {
            let area = VirtualScreen::current();
            (area.x, area.y)
        }
    }
}

/// 坐标所在显示器；不在任何显示器内时优先主屏，再退回整块虚拟桌面。
fn host_monitor(
    monitors: &[MonitorInfo],
    x: i32,
    y: i32,
    fallback: VirtualScreen,
) -> VirtualScreen {
    monitors
        .iter()
        .find(|monitor| inside(monitor.rect.as_rect(), (x, y)))
        .or_else(|| monitors.iter().find(|monitor| monitor.primary))
        .map(|monitor| monitor.rect)
        .unwrap_or(fallback)
}

/// 两个矩形的重叠面积（物理像素）。
fn overlap_area(left: RectI, right: RectI) -> i64 {
    let width = (left.x + left.width).min(right.x + right.width) - left.x.max(right.x);
    let height = (left.y + left.height).min(right.y + right.height) - left.y.max(right.y);
    if width <= 0 || height <= 0 {
        0
    } else {
        i64::from(width) * i64::from(height)
    }
}

/// 与矩形重叠面积最大的显示器；完全不重叠时为 None。
fn largest_overlap_monitor(monitors: &[MonitorInfo], rect: RectI) -> Option<&MonitorInfo> {
    monitors
        .iter()
        .map(|monitor| (monitor, overlap_area(rect, monitor.rect.as_rect())))
        .filter(|(_, overlap)| *overlap > 0)
        .max_by_key(|(_, overlap)| *overlap)
        .map(|(monitor, _)| monitor)
}

/// 按各显示器 DPI 预建界面字体，避免跨屏时字号不一致。
unsafe fn build_fonts(monitors: &[MonitorInfo], fallback: f32) -> Vec<(f32, HFONT)> {
    let mut scales: Vec<f32> = monitors
        .iter()
        .map(|monitor| scale_from_dpi(monitor.dpi_x.max(monitor.dpi_y)))
        .collect();
    scales.push(fallback.max(1.0));
    scales.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    scales.dedup_by(|left, right| (*left - *right).abs() < 0.01);
    unsafe {
        scales
            .into_iter()
            .map(|scale| (scale, create_font(scale)))
            .collect()
    }
}

/// 生成压暗且不透明的 BGRA 副本。
fn dim_bgra(bgra: &[u8]) -> Vec<u8> {
    const FACTOR: u16 = 115;
    let mut dimmed = bgra.to_vec();
    for pixel in dimmed.as_chunks_mut::<4>().0 {
        for channel in &mut pixel[..3] {
            *channel = ((*channel as u16 * FACTOR) / 255) as u8;
        }
        pixel[3] = 255;
    }
    dimmed
}

/// 尽力把窗口置前；必要时临时附加前台线程输入队列。
fn force_foreground(hwnd: HWND) -> bool {
    unsafe {
        if SetForegroundWindow(hwnd).0 != 0 {
            return true;
        }
        let foreground = GetForegroundWindow();
        if foreground.0.is_null() {
            return false;
        }
        let foreground_thread = GetWindowThreadProcessId(foreground, None);
        let our_thread = GetCurrentThreadId();
        if AttachThreadInput(our_thread, foreground_thread, true).0 == 0 {
            return false;
        }
        let result = SetForegroundWindow(hwnd).0 != 0;
        let _ = AttachThreadInput(our_thread, foreground_thread, false);
        result
    }
}

/// 计算放大镜左上角：默认在光标右下，越界时翻到上方/左侧并夹紧。
fn magnifier_origin(cursor: (i32, i32), side: i32, bounds: RectI, gap: i32) -> (i32, i32) {
    let mut x = cursor.0 + gap;
    let mut y = cursor.1 + gap;
    if x + side > bounds.x + bounds.width {
        x = cursor.0 - gap - side;
    }
    if y + side > bounds.y + bounds.height {
        y = cursor.1 - gap - side;
    }
    x = x.clamp(bounds.x, (bounds.x + bounds.width - side).max(bounds.x));
    y = y.clamp(bounds.y, (bounds.y + bounds.height - side).max(bounds.y));
    (x, y)
}

/// 冻结帧中指定屏幕像素的 `#RRGGBB` 文本；越界返回 None。
fn pixel_hex(frame: &Frame, x: i32, y: i32) -> Option<String> {
    let local_x = x - frame.origin.0;
    let local_y = y - frame.origin.1;
    if local_x < 0 || local_y < 0 || local_x as u32 >= frame.width || local_y as u32 >= frame.height
    {
        return None;
    }
    let offset = (local_y as usize * frame.width as usize + local_x as usize) * 4;
    let pixel = &frame.bgra[offset..offset + 4];
    Some(format!("#{:02X}{:02X}{:02X}", pixel[2], pixel[1], pixel[0]))
}

/// 把采样区域按最近邻放大后直接写入合成缓冲。
fn fill_magnifier(
    frame: &Frame,
    composed: &mut [u8],
    composed_width: usize,
    layout: &MagnifierLayout,
) {
    let composed_height = composed.len() / (composed_width * 4);
    let source_width = frame.width as i32;
    let source_height = frame.height as i32;

    for cell_y in 0..MAGNIFIER_SAMPLES {
        let source_y = layout.sy + cell_y;
        if source_y < 0 || source_y >= source_height {
            continue;
        }
        for cell_x in 0..MAGNIFIER_SAMPLES {
            let source_x = layout.sx + cell_x;
            if source_x < 0 || source_x >= source_width {
                continue;
            }
            let source_offset = (source_y as usize * frame.width as usize + source_x as usize) * 4;
            let pixel = &frame.bgra[source_offset..source_offset + 4];
            let origin_x = layout.x + cell_x * layout.cell;
            let origin_y = layout.y + cell_y * layout.cell;

            for offset_y in 0..layout.cell {
                let target_y = origin_y + offset_y;
                if target_y < 0 || target_y as usize >= composed_height {
                    continue;
                }
                let row = target_y as usize * composed_width;
                for offset_x in 0..layout.cell {
                    let target_x = origin_x + offset_x;
                    if target_x < 0 || target_x as usize >= composed_width {
                        continue;
                    }
                    let target = (row + target_x as usize) * 4;
                    composed[target..target + 4].copy_from_slice(pixel);
                }
            }
        }
    }
}

/// 用画刷填充客户区矩形。
unsafe fn fill(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    brush: HBRUSH,
) {
    unsafe {
        let rect = windows::Win32::Foundation::RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
        let _ = FillRect(hdc, &rect, brush);
    }
}

/// 判断点是否位于矩形内（右、下边界不含）。
fn inside(rect: RectI, point: (i32, i32)) -> bool {
    point.0 >= rect.x
        && point.1 >= rect.y
        && point.0 < rect.x + rect.width
        && point.1 < rect.y + rect.height
}

/// ARGB 转 COLORREF（GDI 的 0x00BBGGRR）。
fn argb_to_colorref(argb: u32) -> COLORREF {
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    COLORREF((b << 16) | (g << 8) | r)
}

/// 返回工具栏动作的提示文字。
fn tooltip_text(action: ToolbarAction, tool: Tool) -> String {
    match action {
        ToolbarAction::Tool(tool) => format!(
            "{} ({})",
            tool.name(),
            char::from_u32(tool.shortcut() as u32).unwrap_or('?')
        ),
        ToolbarAction::Color(_) => "颜色".to_string(),
        ToolbarAction::Width(delta) => {
            let label = if tool == Tool::Text {
                "字号"
            } else if tool == Tool::Mosaic {
                "马赛克大小"
            } else {
                "线宽"
            };
            if delta < 0 {
                format!("{label} −")
            } else {
                format!("{label} +")
            }
        }
        ToolbarAction::Undo => "撤销 (Ctrl+Z)".to_string(),
        ToolbarAction::Redo => "重做 (Ctrl+Y)".to_string(),
        ToolbarAction::Copy => "复制 (Ctrl+C)".to_string(),
        ToolbarAction::Pin => "贴图".to_string(),
        ToolbarAction::LongShot => "长截图".to_string(),
        ToolbarAction::Window => "截窗口".to_string(),
        ToolbarAction::HighlightAlpha => "高亮透明度".to_string(),
        ToolbarAction::ArrowStyle => "箭头样式（实心/开放）".to_string(),
        ToolbarAction::TextBackground => "文字背景".to_string(),
        ToolbarAction::RegionInput => "精确选区 x,y,w,h".to_string(),
        ToolbarAction::Save => "保存 (Ctrl+S)".to_string(),
        ToolbarAction::Cancel => "关闭 (Esc)".to_string(),
        ToolbarAction::Noop => String::new(),
    }
}

/// 取 LPARAM 低 16 位的带符号值。
fn loword(value: isize) -> i32 {
    ((value as usize) & 0xFFFF) as u16 as i16 as i32
}

/// 解析 `x,y,w,h`，并要求区域在虚拟桌面内。
fn parse_region_text(text: &str, area: VirtualScreen) -> Option<RectI> {
    let mut values = text
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<i32>().ok());
    let rect = RectI::new(
        values.next()?,
        values.next()?,
        values.next()?,
        values.next()?,
    );
    (rect.width > 1 && rect.height > 1 && area.contains(rect)).then_some(rect)
}

/// 取 LPARAM 高 16 位的带符号值。
fn hiword(value: isize) -> i32 {
    (((value as usize) >> 16) & 0xFFFF) as u16 as i16 as i32
}

/// 取窗口绑定的 Overlay 状态（仅窗口存续期内有效）。
unsafe fn state(hwnd: HWND) -> Option<&'static mut Overlay> {
    unsafe { crate::ui::kit::window::state(hwnd) }
}

/// 遮罩窗口过程：转发绘制、输入与文字编辑消息。
unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Overlay 指针由 WM_NCCREATE 写入，窗口销毁前保持有效。
    unsafe {
        // 步骤 1：创建时把 Overlay 指针绑定到 GWLP_USERDATA。
        match message {
            WM_NCCREATE => {
                crate::ui::kit::window::bind_from_create(hwnd, lparam);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            WM_CREATE => {
                if let Some(overlay) = state(hwnd) {
                    overlay.hwnd = hwnd;
                }
                LRESULT(0)
            }
            // 步骤 2：绘制、鼠标、键盘与光标消息。
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                if let Some(overlay) = state(hwnd) {
                    overlay.paint();
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(overlay) = state(hwnd) {
                    let point = overlay.screen_point(lparam);
                    overlay.on_mouse_move(point);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if let Some(overlay) = state(hwnd) {
                    let point = overlay.screen_point(lparam);
                    overlay.on_mouse_down(point);
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                if let Some(overlay) = state(hwnd) {
                    let point = overlay.screen_point(lparam);
                    overlay.on_double_click(point);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if let Some(overlay) = state(hwnd) {
                    let point = overlay.screen_point(lparam);
                    overlay.on_mouse_up(point);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                if let Some(overlay) = state(hwnd) {
                    overlay.cancel();
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if let Some(overlay) = state(hwnd) {
                    overlay.handle_key(wparam);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if let Some(overlay) = state(hwnd) {
                    overlay.update_cursor();
                }
                LRESULT(1)
            }
            // 步骤 3：定时器与文字编辑消息。
            WM_TIMER => {
                if let Some(overlay) = state(hwnd) {
                    match wparam.0 {
                        TIMER_SCRIPT => overlay.confirm(OutputAction::Copy),
                        TIMER_TOOLTIP => {
                            let _ = KillTimer(Some(hwnd), TIMER_TOOLTIP);
                            if overlay.toolbar_hover.is_some() {
                                overlay.tooltip_action = overlay.toolbar_hover;
                                overlay.invalidate();
                            }
                        }
                        TIMER_COPY => {
                            let _ = KillTimer(Some(hwnd), TIMER_COPY);
                            overlay.copied_color = None;
                            overlay.invalidate();
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_TEXT_COMMIT => {
                if let Some(overlay) = state(hwnd) {
                    overlay.commit_text();
                }
                LRESULT(0)
            }
            WM_TEXT_CANCEL => {
                if let Some(overlay) = state(hwnd) {
                    overlay.cancel_text();
                }
                LRESULT(0)
            }
            // 步骤 4：EDIT 文字颜色跟随当前色，背景保持透明。
            WM_CTLCOLOREDIT => {
                if let Some(overlay) = state(hwnd) {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    let _ = SetTextColor(hdc, argb_to_colorref(overlay.color));
                    let _ = SetBkMode(hdc, TRANSPARENT);
                    return LRESULT(GetStockObject(NULL_BRUSH).0 as isize);
                }
                LRESULT(0)
            }
            WM_NCHITTEST => LRESULT(HTCLIENT as isize),
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(x: i32, y: i32, width: i32, height: i32, primary: bool, dpi: u32) -> MonitorInfo {
        MonitorInfo {
            device: format!("monitor-{x}-{y}"),
            rect: VirtualScreen {
                x,
                y,
                width,
                height,
            },
            primary,
            dpi_x: dpi,
            dpi_y: dpi,
        }
    }

    #[test]
    fn overlap_area_handles_intersection_and_touching() {
        let left = RectI::new(0, 0, 100, 100);
        assert_eq!(overlap_area(left, RectI::new(50, 50, 100, 100)), 2500);
        assert_eq!(overlap_area(left, RectI::new(100, 0, 100, 100)), 0);
        assert_eq!(overlap_area(left, RectI::new(-200, -200, 100, 100)), 0);
    }

    #[test]
    fn host_monitor_prefers_pointer_monitor_and_falls_back() {
        let primary = monitor(0, 0, 2560, 1600, true, 144);
        let secondary = monitor(2560, 160, 2560, 1440, false, 96);
        let monitors = vec![primary.clone(), secondary.clone()];
        let fallback = VirtualScreen {
            x: 0,
            y: 0,
            width: 5120,
            height: 1600,
        };

        assert_eq!(host_monitor(&monitors, 3000, 500, fallback), secondary.rect);
        // 副屏上方 160px 的空隙不在任何显示器内，退回主屏。
        assert_eq!(host_monitor(&monitors, 3000, 20, fallback), primary.rect);
        assert_eq!(host_monitor(&[], 10, 10, fallback), fallback);
    }

    #[test]
    fn largest_overlap_monitor_picks_bigger_side_of_cross_screen_selection() {
        let primary = monitor(0, 0, 2560, 1600, true, 144);
        let secondary = monitor(2560, 160, 2560, 1440, false, 96);
        let monitors = vec![primary.clone(), secondary.clone()];

        // 整块虚拟桌面：主屏面积更大，工具栏归主屏。
        let full = RectI::new(0, 0, 5120, 1600);
        assert_eq!(
            largest_overlap_monitor(&monitors, full).unwrap().rect,
            primary.rect
        );

        // 大部分落在副屏：归副屏。
        let mostly_secondary = RectI::new(2000, 200, 3000, 1200);
        assert_eq!(
            largest_overlap_monitor(&monitors, mostly_secondary)
                .unwrap()
                .rect,
            secondary.rect
        );

        // 完全不在任何显示器内（例如只覆盖副屏上方的空隙）时没有归属。
        let gap = RectI::new(3000, 0, 400, 100);
        assert!(largest_overlap_monitor(&monitors, gap).is_none());
    }

    #[test]
    fn pixel_hex_reads_bgra_in_rgb_order() {
        let frame = Frame {
            width: 2,
            height: 1,
            origin: (100, 200),
            bgra: vec![10, 20, 30, 255, 1, 2, 3, 255],
        };

        assert_eq!(pixel_hex(&frame, 100, 200).as_deref(), Some("#1E140A"));
        assert_eq!(pixel_hex(&frame, 101, 200).as_deref(), Some("#030201"));
        assert!(pixel_hex(&frame, 99, 200).is_none());
        assert!(pixel_hex(&frame, 102, 200).is_none());
    }

    #[test]
    fn magnifier_origin_flips_and_clamps_near_edges() {
        let bounds = RectI::new(0, 0, 1000, 800);

        assert_eq!(magnifier_origin((100, 100), 120, bounds, 16), (116, 116));
        // 贴右/下边缘时翻到光标的左上。
        assert_eq!(magnifier_origin((980, 100), 120, bounds, 16), (844, 116));
        assert_eq!(magnifier_origin((100, 780), 120, bounds, 16), (116, 644));
        assert_eq!(magnifier_origin((990, 790), 120, bounds, 16), (854, 654));
    }

    #[test]
    fn fill_magnifier_repeats_each_source_pixel() {
        let frame = Frame {
            width: MAGNIFIER_SAMPLES as u32,
            height: MAGNIFIER_SAMPLES as u32,
            origin: (0, 0),
            bgra: [7u8, 8, 9, 255]
                .iter()
                .copied()
                .cycle()
                .take(MAGNIFIER_SAMPLES as usize * MAGNIFIER_SAMPLES as usize * 4)
                .collect(),
        };
        let layout = MagnifierLayout {
            x: 0,
            y: 0,
            side: 30,
            cell: 2,
            sx: 0,
            sy: 0,
            center: (0, 0),
            scale: 1.0,
            bounds: RectI::new(0, 0, 100, 100),
            hex: "#090807".to_string(),
        };

        let mut composed = vec![0u8; 30 * 30 * 4];
        fill_magnifier(&frame, &mut composed, 30, &layout);
        for pixel in composed.as_chunks::<4>().0 {
            assert_eq!(pixel, &[7, 8, 9, 255]);
        }
    }
}
