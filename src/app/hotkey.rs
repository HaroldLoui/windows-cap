//! 常驻模式：托盘、全局热键、单实例与截图流程。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_Q,
};
use windows::Win32::UI::Shell::NIN_SELECT;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, KillTimer, MB_ICONINFORMATION,
    MB_OK, MSG, MessageBoxW, PostQuitMessage, RegisterClassW, SW_HIDE, SetTimer, SetWindowLongPtrW,
    ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY,
    WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCCREATE, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use super::autostart;
use super::config::{Config, DEFAULT_CAPTURE_HOTKEY, DEFAULT_QUIT_HOTKEY, Hotkey};
use super::config_watch::{ConfigWatcher, WM_APP_CONFIG_CHANGED};
use super::single_instance::{self, SingleInstance, WM_APP_ACTIVATE};
use super::tray::{Tray, TrayCommand, WM_TRAY};
use super::update::{self, UpdateInfo, WM_APP_UPDATE_FOUND};
use crate::capture::{CaptureBackend, GdiBackend, RectI, VirtualScreen};
use crate::output::{clipboard, files};
use crate::ui::{self, OutputAction, OverlayOptions, OverlayResult};
use crate::util::error::{AppError, Result};
use crate::util::resources::process_resources;

const HOTKEY_CAPTURE: i32 = 1;
const HOTKEY_QUIT: i32 = 2;
const TIMER_DELAY: usize = 1;
const TRAY_DELAY_MS: u32 = 3000;

static CAPTURING: AtomicBool = AtomicBool::new(false);

/// 常驻：托盘 + 全局热键 + 单实例。
pub fn run_resident(config_path: Option<PathBuf>) -> Result<()> {
    // 步骤 1：单实例检查；已有实例则转发命令或激活。
    let single_instance = SingleInstance::acquire()?;
    if single_instance.already_running() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !args.is_empty() && single_instance::forward_to_existing(&args) {
            log::info!("已转交给运行中的 window-cap");
        } else if single_instance::activate_existing() {
            log::info!("window-cap 已在运行");
        } else {
            log::warn!("window-cap 已在运行（未找到常驻窗口）");
        }
        return Ok(());
    }

    // 步骤 2：初始化控制台与配置。
    hide_own_console();

    let path = Config::path(config_path.as_deref());
    let (config, warning) = Config::load_or_create(&path);
    if let Some(warning) = &warning {
        log::warn!("配置: {warning}");
        ::log::warn!("{warning}");
    }

    // 步骤 3：创建隐藏窗口、托盘并注册热键。
    unsafe {
        let hinstance = HINSTANCE(GetModuleHandleW(None)?.0);
        let mut window_class: WNDCLASSW = std::mem::zeroed();
        window_class.style = CS_HREDRAW | CS_VREDRAW;
        window_class.lpfnWndProc = Some(hotkey_wndproc);
        window_class.hInstance = hinstance;
        window_class.lpszClassName = w!("window_cap_hotkey");
        let _ = RegisterClassW(&window_class);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("window_cap_hotkey"),
            w!("window-cap"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )?;

        let mut app = Box::new(App {
            hwnd,
            config,
            config_path: path,
            tray: None,
            watcher: None,
            update: None,
            capture_label: DEFAULT_CAPTURE_HOTKEY.to_string(),
            quit_label: DEFAULT_QUIT_HOTKEY.to_string(),
        });

        ::log::info!("resident window hwnd={hwnd:?}");

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *app) as *mut App as isize);

        // 监听配置文件变化：写入后自动重载，无需手动操作。
        let watch_path = app.config_path.clone();
        app.watcher = Some(ConfigWatcher::spawn(hwnd, &watch_path));

        match Tray::add(hwnd, "window-cap - 截图工具") {
            Ok(tray) => app.tray = Some(tray),
            Err(error) => {
                log::error!("托盘不可用: {error}");
                ::log::warn!("tray unavailable: {error}");
            }
        }

        if let Some(warning) = &warning {
            app.notify(warning, true);
        }

        if app.apply_hotkeys() {
            let tooltip = format!("window-cap - {} 截图", app.capture_label);
            if let Some(tray) = &app.tray {
                tray.set_tooltip(&tooltip);
            }
            log::info!("window-cap 已启动");
            log::info!("  截图: {}", app.capture_label);
            if app.quit_label.is_empty() {
                log::info!("  退出: 托盘菜单");
            } else {
                log::info!("  退出: {}", app.quit_label);
            }
            ::log::info!(
                "resident started: capture={} quit={}",
                app.capture_label,
                app.quit_label
            );
        }

        // 步骤 3.5：启动后按配置检查更新（后台线程，不阻塞界面）。
        if app.config.update.check_on_start {
            update::spawn_check(hwnd, false);
        }

        // 步骤 4：进入消息循环，退出时清理资源。
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CAPTURE);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_QUIT);
        drop(app);
    }

    Ok(())
}

/// 不走热键，直接执行一次截图流程（测试/脚本用）。
pub fn run_once(config_path: Option<PathBuf>, delay_ms: u64) -> Result<()> {
    let path = Config::path(config_path.as_deref());
    let (config, warning) = Config::load_or_create(&path);
    if let Some(warning) = warning {
        log::warn!("配置: {warning}");
    }

    if delay_ms > 0 {
        log::info!("{delay_ms} ms 后截图…");
        std::thread::sleep(Duration::from_millis(delay_ms));
    }

    match capture_flow(None, &config, false, true)? {
        Some(outcome) => {
            log::info!("{}", outcome.message());
            Ok(())
        }
        None => {
            log::info!("已取消");
            Ok(())
        }
    }
}

/// 遮罩压力测试：脚本化选区，反复创建/绘制/确认遮罩，检查句柄泄漏。
pub fn run_overlay_selftest(iterations: u32) -> Result<()> {
    // 步骤 1：确定脚本化选区。
    let screen = VirtualScreen::current();
    if screen.width <= 0 || screen.height <= 0 {
        return Err(AppError::msg("虚拟桌面尺寸无效"));
    }

    let width = 320.min(screen.width);
    let height = 200.min(screen.height);
    let rect = RectI::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );

    let mut backend = GdiBackend;

    // 步骤 2：预热，避免 GDI/USER 懒分配被误判为泄漏。
    let warmup = 3.min(iterations);
    for _ in 0..warmup {
        let frame = backend.capture(screen)?;
        let _ = ui::select(
            frame,
            screen,
            OverlayOptions {
                scripted: Some(rect),
                script_delay_ms: 40,
                allow_pin: false,
                allow_long: false,
                window: None,
            },
        )?;
    }

    // 步骤 3：循环创建遮罩并校验选区结果。
    let (gdi_before, user_before, memory_before) = process_resources()?;
    let started = Instant::now();
    let mut confirmed = 0u32;

    for index in 0..iterations {
        let frame = backend.capture(screen)?;
        match ui::select(
            frame,
            screen,
            OverlayOptions {
                scripted: Some(rect),
                script_delay_ms: 40,
                allow_pin: false,
                allow_long: false,
                window: None,
            },
        )? {
            OverlayResult::Confirmed {
                image,
                rect: selected,
                action: _,
            } if selected == rect
                && image.width == rect.width as u32
                && image.height == rect.height as u32 =>
            {
                confirmed += 1;
            }
            _ => {
                return Err(AppError::msg(format!(
                    "第 {} 次脚本化选区结果异常",
                    index + 1
                )));
            }
        }
    }

    // 步骤 4：统计句柄与耗时并判定泄漏。
    let elapsed = started.elapsed();
    let (gdi_after, user_after, memory_after) = process_resources()?;
    let gdi_delta = gdi_after as i64 - gdi_before as i64;
    let user_delta = user_after as i64 - user_before as i64;

    log::info!(
        "overlay selftest: {confirmed}/{iterations} 次确认（预热 {warmup} 次），平均 {:.1} ms/次",
        elapsed.as_secs_f64() * 1000.0 / iterations as f64
    );
    log::info!(
        "GDI {} -> {} ({:+})，USER {} -> {} ({:+})，内存 {:.1} -> {:.1} MB",
        gdi_before,
        gdi_after,
        gdi_delta,
        user_before,
        user_after,
        user_delta,
        memory_before as f64 / 1024.0 / 1024.0,
        memory_after as f64 / 1024.0 / 1024.0
    );

    if gdi_delta > 2 || user_delta > 2 {
        return Err(AppError::msg(format!(
            "遮罩窗口句柄泄漏: GDI {gdi_delta:+}, USER {user_delta:+}"
        )));
    }

    Ok(())
}

struct CaptureOutcome {
    width: u32,
    height: u32,
    path: Option<PathBuf>,
    copied: bool,
    pinned: bool,
    long: bool,
}

impl CaptureOutcome {
    fn message(&self) -> String {
        if self.pinned {
            return format!(
                "已贴图 {}×{}（拖动移动，Ctrl+滚轮缩放，Esc/双击关闭）",
                self.width, self.height
            );
        }
        if self.long {
            let mut text = format!("已生成长图 {}×{}", self.width, self.height);
            if let Some(path) = &self.path {
                text.push_str(&format!("，已保存到 {}", path.display()));
            }
            if self.copied {
                text.push_str("，已复制");
            }
            return text;
        }
        match (&self.path, self.copied) {
            (Some(path), false) => format!(
                "已保存 {}×{} 到 {}",
                self.width,
                self.height,
                path.display()
            ),
            _ => format!("已截图 {}×{}", self.width, self.height),
        }
    }
}

fn capture_flow(
    scripted: Option<RectI>,
    config: &Config,
    allow_pin: bool,
    allow_long: bool,
) -> Result<Option<CaptureOutcome>> {
    // 步骤 1：抓取整屏作为遮罩冻结帧。
    let screen = VirtualScreen::current();
    if screen.width <= 0 || screen.height <= 0 {
        return Err(AppError::msg("虚拟桌面尺寸无效"));
    }

    let mut backend = GdiBackend;
    let started = Instant::now();
    let frame = backend.capture(screen)?;
    let capture_ms = started.elapsed().as_secs_f64() * 1000.0;

    // 步骤 2：进入遮罩完成选区与标注。
    let window = crate::capture::window::foreground_window_rect();
    let result = ui::select(
        frame,
        screen,
        OverlayOptions {
            scripted,
            script_delay_ms: 80,
            allow_pin,
            allow_long,
            window,
        },
    )?;

    // 步骤 3：按确认结果输出图片、贴图或结束。
    match result {
        OverlayResult::Confirmed { image, action, .. } => {
            let (copied, path) = match action {
                OutputAction::Copy => {
                    clipboard::put(&image)?;
                    clipboard::schedule_clear(config.capture.clipboard_clear_seconds);
                    (true, None)
                }
                OutputAction::Save => {
                    let target = files::path_in(&config.save_dir());
                    files::save_png(&image, &target)?;
                    (false, Some(target))
                }
            };

            ::log::info!(
                "capture ok {}x{} capture_ms={:.1} copied={} saved={}",
                image.width,
                image.height,
                capture_ms,
                copied,
                path.is_some()
            );

            Ok(Some(CaptureOutcome {
                width: image.width,
                height: image.height,
                path,
                copied,
                pinned: false,
                long: false,
            }))
        }
        OverlayResult::Pinned { image } => {
            let width = image.width;
            let height = image.height;
            ui::pin::show(image)?;
            ::log::info!("pinned capture {width}x{height}");
            Ok(Some(CaptureOutcome {
                width,
                height,
                path: None,
                copied: false,
                pinned: true,
                long: false,
            }))
        }
        OverlayResult::LongShot { rect } => {
            let Some(image) = ui::long_shot::capture(rect, config.capture.long_max_height)? else {
                ::log::info!("long shot cancelled");
                return Ok(None);
            };
            let target = files::path_in(&config.save_dir());
            let saved = files::save_png(&image, &target);
            if let Err(error) = &saved {
                ::log::warn!("long shot save failed: {error}");
            }
            let copied = clipboard::put(&image);
            if let Err(error) = &copied {
                ::log::warn!("long shot copy failed: {error}");
            } else {
                clipboard::schedule_clear(config.capture.clipboard_clear_seconds);
            }
            ::log::info!(
                "long shot ok {}x{} saved={} copied={}",
                image.width,
                image.height,
                saved.is_ok(),
                copied.is_ok()
            );
            Ok(Some(CaptureOutcome {
                width: image.width,
                height: image.height,
                path: saved.ok().map(|_| target),
                copied: copied.is_ok(),
                pinned: false,
                long: true,
            }))
        }
        OverlayResult::Cancelled => {
            ::log::info!("capture cancelled");
            Ok(None)
        }
    }
}

struct App {
    hwnd: HWND,
    config: Config,
    config_path: PathBuf,
    tray: Option<Tray>,
    watcher: Option<ConfigWatcher>,
    update: Option<UpdateInfo>,
    capture_label: String,
    quit_label: String,
}

impl App {
    fn notify(&self, message: &str, is_error: bool) {
        if let Some(tray) = &self.tray {
            tray.notify(message, is_error);
        }
        if is_error {
            log::error!("{message}");
        } else {
            log::info!("{message}");
        }
    }

    fn apply_hotkeys(&mut self) -> bool {
        let (capture, quit) = unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_CAPTURE);
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_QUIT);
            register_hotkeys(self.hwnd, &self.config)
        };

        let Some(capture) = capture else {
            self.notify(
                "截图热键全部被占用（配置热键 / Ctrl+Alt+A / Ctrl+Shift+A / Ctrl+Alt+X）",
                true,
            );
            return false;
        };

        self.capture_label = capture.label();
        match quit {
            Some(quit) => {
                self.quit_label = quit.label();
            }
            None => {
                self.quit_label.clear();
                self.notify("退出热键被占用，可用托盘菜单退出", true);
            }
        }

        if Hotkey::parse(&self.config.hotkey.capture).ok() != Some(capture) {
            self.notify(
                &format!(
                    "配置热键 {} 不可用，已改用 {}",
                    self.config.hotkey.capture, self.capture_label
                ),
                false,
            );
        }

        true
    }

    fn start_capture(&mut self, delayed: bool) {
        if CAPTURING.swap(true, Ordering::SeqCst) {
            return;
        }

        if delayed {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_DELAY, TRAY_DELAY_MS, None);
            }
            return;
        }

        self.do_capture();
        CAPTURING.store(false, Ordering::SeqCst);
    }

    fn do_capture(&mut self) {
        match capture_flow(None, &self.config, true, true) {
            Ok(Some(outcome)) => {
                if outcome.path.is_some() {
                    self.notify(&outcome.message(), false);
                }
            }
            Ok(None) => {
                ::log::info!("capture cancelled by user");
            }
            Err(error) => {
                ::log::error!("capture failed: {error}");
                self.notify(&format!("截图失败: {error}"), true);
            }
        }
    }

    fn on_copy_data(&mut self, lparam: LPARAM) {
        if lparam.0 == 0 {
            return;
        }
        let data = lparam.0 as *const COPYDATASTRUCT;
        // 指针由发送方在同步 SendMessageW 期间保证有效，仅在本消息处理内读取。
        let (magic, length, pointer) = unsafe {
            (
                (*data).dwData,
                (*data).cbData as usize,
                (*data).lpData as *const u16,
            )
        };
        if magic == single_instance::RELOAD_MAGIC {
            self.reload_config();
            return;
        }
        if magic != single_instance::FORWARD_MAGIC || length < 2 || pointer.is_null() {
            return;
        }

        let words = length / 2;
        let slice = unsafe { std::slice::from_raw_parts(pointer, words) };
        let text = String::from_utf16_lossy(slice);
        let text = text.trim_end_matches('\0');
        let args: Vec<String> = text.split('\u{1f}').map(str::to_string).collect();
        self.handle_forwarded(args);
    }

    fn handle_forwarded(&mut self, args: Vec<String>) {
        ::log::info!("forwarded command: {args:?}");
        let mut full = vec!["window-cap".to_string()];
        full.extend(args);

        match crate::app::cli::parse_from_args(full) {
            Ok(parsed) => match parsed.command {
                crate::app::cli::Command::Resident { .. } => {
                    self.notify("window-cap 已在运行", false);
                }
                crate::app::cli::Command::Capture(options) => {
                    if CAPTURING.swap(true, Ordering::SeqCst) {
                        self.notify("截图进行中，已忽略转发请求", true);
                        return;
                    }
                    ::log::info!("forwarded capture command");
                    let result = crate::app::capture_command(options);
                    CAPTURING.store(false, Ordering::SeqCst);
                    match result {
                        Ok(()) => self.notify("已执行转发的截图请求", false),
                        Err(error) => {
                            ::log::error!("forwarded capture failed: {error}");
                            self.notify(&format!("转发的截图失败: {error}"), true);
                        }
                    }
                }
                _ => self.notify("只支持转发 --capture 命令", true),
            },
            Err(error) => self.notify(&format!("转发命令解析失败: {error}"), true),
        }
    }

    fn on_tray(&mut self, lparam: LPARAM) {
        let event = ((lparam.0 as usize) & 0xFFFF) as u32;
        match event {
            // V4 通知：左键给 NIN_SELECT / NIN_KEYSELECT，右键给 WM_CONTEXTMENU。
            NIN_SELECT | 1025 | WM_LBUTTONUP | WM_LBUTTONDBLCLK => self.start_capture(false),
            WM_RBUTTONUP | WM_CONTEXTMENU => self.show_menu(),
            _ => {}
        }
    }

    fn show_menu(&mut self) {
        let autostart_enabled = autostart::is_enabled();
        let update_version = self.update.as_ref().map(|info| info.version.as_str());
        let command = self.tray.as_ref().and_then(|tray| {
            tray.show_menu(autostart_enabled, &self.capture_label, update_version)
        });

        let Some(command) = command else {
            return;
        };

        match command {
            TrayCommand::Capture => self.start_capture(false),
            TrayCommand::DelayedCapture => self.start_capture(true),
            TrayCommand::Settings => self.open_settings(),
            TrayCommand::OpenConfig => self.open_config_file(),
            TrayCommand::OpenLogs => self.open_logs_dir(),
            TrayCommand::OpenScreenshots => self.open_screenshots_dir(),
            TrayCommand::ExportConfig => self.export_config(),
            TrayCommand::ImportConfig => self.import_config(),
            TrayCommand::ResetConfig => self.reset_config(),
            TrayCommand::About => self.show_about(),
            TrayCommand::CloseAllPins => crate::ui::pin::close_all(),
            TrayCommand::ToggleAutostart => self.toggle_autostart(),
            TrayCommand::DownloadUpdate => self.download_update(),
            TrayCommand::Quit => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
        }
    }

    fn open_config_file(&self) {
        if let Err(error) = std::process::Command::new("notepad")
            .arg(&self.config_path)
            .spawn()
        {
            self.notify(&format!("打开配置失败: {error}"), true);
        }
    }

    fn open_logs_dir(&self) {
        if let Some(dir) = crate::util::log::dir() {
            self.open_directory(&dir, "日志目录");
        } else {
            self.notify("无法定位日志目录", true);
        }
    }

    fn open_screenshots_dir(&self) {
        let dir = self.config.save_dir();
        if let Err(error) = std::fs::create_dir_all(&dir) {
            self.notify(&format!("创建截图目录失败: {error}"), true);
            return;
        }
        self.open_directory(&dir, "截图目录");
    }

    fn open_directory(&self, dir: &std::path::Path, label: &str) {
        if let Err(error) = std::process::Command::new("explorer").arg(dir).spawn() {
            self.notify(&format!("打开{label}失败: {error}"), true);
        }
    }

    fn export_config(&self) {
        match toml::to_string_pretty(&self.config) {
            Ok(text) => match clipboard::put_text(&text) {
                Ok(()) => self.notify("配置已复制到剪贴板", false),
                Err(error) => self.notify(&format!("复制配置失败: {error}"), true),
            },
            Err(error) => self.notify(&format!("序列化配置失败: {error}"), true),
        }
    }

    fn import_config(&mut self) {
        let text = match clipboard::get_text() {
            Ok(text) => text,
            Err(error) => {
                self.notify(&format!("读取剪贴板失败: {error}"), true);
                return;
            }
        };
        let config = match toml::from_str::<Config>(&text) {
            Ok(config) => config.sanitize(),
            Err(error) => {
                self.notify(&format!("配置格式错误: {error}"), true);
                return;
            }
        };
        if let Err(error) = config.save(&self.config_path) {
            self.notify(&format!("保存配置失败: {error}"), true);
            return;
        }
        self.config = config;
        let _ = self.apply_hotkeys();
        self.notify("配置已从剪贴板导入", false);
    }

    fn reset_config(&mut self) {
        let config = Config::default();
        if let Err(error) = config.save(&self.config_path) {
            self.notify(&format!("保存默认配置失败: {error}"), true);
            return;
        }
        self.config = config;
        let _ = self.apply_hotkeys();
        self.notify("已恢复默认配置", false);
    }

    fn show_about(&self) {
        let text = format!(
            "window-cap {}\n\n截图：{}\n退出：{}\n配置：{}\n\nRust + windows-rs",
            env!("CARGO_PKG_VERSION"),
            self.capture_label,
            self.quit_label,
            self.config_path.display()
        );
        let text = crate::ui::kit::text::wide(&text);
        unsafe {
            let _ = MessageBoxW(
                Some(self.hwnd),
                PCWSTR(text.as_ptr()),
                w!("关于 window-cap"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    /// 下载并启动 MSI 更新，随后退出当前实例。
    fn download_update(&mut self) {
        let Some(info) = self.update.clone() else {
            return;
        };
        self.notify(&format!("正在下载更新 v{}…", info.version), false);
        match update::download(&info) {
            Ok(path) => match update::install(&path) {
                Ok(()) => {
                    self.notify("更新已下载，正在安装并重启…", false);
                    unsafe {
                        let _ = DestroyWindow(self.hwnd);
                    }
                }
                Err(error) => self.notify(&format!("启动安装程序失败: {error}"), true),
            },
            Err(error) => self.notify(&format!("下载更新失败: {error}"), true),
        }
    }

    fn open_settings(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_CAPTURE);
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_QUIT);
        }
        match crate::ui::settings::open(&self.config, &self.config_path) {
            Ok(Some(config)) => {
                self.config = config;
                if self.apply_hotkeys() {
                    if let Some(tray) = &self.tray {
                        tray.set_tooltip(&format!("window-cap - {} 截图", self.capture_label));
                    }
                    self.notify("设置已保存", false);
                }
            }
            Ok(None) => {
                let _ = self.apply_hotkeys();
            }
            Err(error) => {
                self.notify(&format!("打开设置失败: {error}"), true);
                let _ = self.apply_hotkeys();
            }
        }
    }

    fn reload_config(&mut self) {
        // 只读不落盘：文件半写或格式错误时保留当前配置，不能覆盖用户文件。
        match Config::load(&self.config_path) {
            Ok(config) if config == self.config => {
                ::log::info!("config unchanged: {}", self.config_path.display());
            }
            Ok(config) => {
                self.config = config;
                if self.apply_hotkeys() {
                    let tooltip = format!("window-cap - {} 截图", self.capture_label);
                    if let Some(tray) = &self.tray {
                        tray.set_tooltip(&tooltip);
                    }
                    ::log::info!(
                        "config reloaded from {}: capture={} quit={}",
                        self.config_path.display(),
                        self.capture_label,
                        self.quit_label
                    );
                    self.notify(
                        &format!("配置已重新加载，截图热键 {}", self.capture_label),
                        false,
                    );
                }
            }
            Err(error) => {
                ::log::warn!("config reload failed: {error}");
                self.notify(&format!("配置未重新加载：{error}"), true);
            }
        }
    }

    fn toggle_autostart(&mut self) {
        let enabled = autostart::is_enabled();
        match autostart::set_enabled(!enabled) {
            Ok(()) => {
                if enabled {
                    self.notify("已关闭开机自启", false);
                } else {
                    self.notify("已开启开机自启", false);
                }
            }
            Err(error) => self.notify(&format!("设置开机自启失败: {error}"), true),
        }
    }
}

/// 注册截图/退出热键，失败时按候选列表退避。
unsafe fn register_hotkeys(hwnd: HWND, config: &Config) -> (Option<Hotkey>, Option<Hotkey>) {
    unsafe {
        // 步骤 1：截图热键优先用配置值，失败则依次退避候选。
        let mut capture = None;
        for text in [
            config.hotkey.capture.as_str(),
            DEFAULT_CAPTURE_HOTKEY,
            "Ctrl+Shift+A",
            "Ctrl+Alt+X",
        ] {
            let Ok(hotkey) = Hotkey::parse(text) else {
                continue;
            };
            if RegisterHotKey(
                Some(hwnd),
                HOTKEY_CAPTURE,
                hotkey.modifiers | MOD_NOREPEAT,
                hotkey.virtual_key,
            )
            .is_ok()
            {
                capture = Some(hotkey);
                break;
            }
        }

        let Some(capture) = capture else {
            return (None, None);
        };

        // 步骤 2：退出热键避开与截图热键冲突。
        let same_modifiers = Hotkey {
            modifiers: capture.modifiers,
            virtual_key: VK_Q.0 as u32,
        };

        let mut quit_candidates = vec![
            config.hotkey.quit.clone(),
            same_modifiers.label(),
            DEFAULT_QUIT_HOTKEY.to_string(),
        ];
        quit_candidates.dedup();

        let mut quit = None;
        for text in quit_candidates {
            let Ok(hotkey) = Hotkey::parse(&text) else {
                continue;
            };
            if hotkey == capture {
                continue;
            }
            if RegisterHotKey(
                Some(hwnd),
                HOTKEY_QUIT,
                hotkey.modifiers | MOD_NOREPEAT,
                hotkey.virtual_key,
            )
            .is_ok()
            {
                quit = Some(hotkey);
                break;
            }
        }

        (Some(capture), quit)
    }
}

unsafe fn state(hwnd: HWND) -> Option<&'static mut App> {
    // SAFETY: 窗口存活期间 GWLP_USERDATA 由本模块写入，仅在消息处理内使用。
    unsafe {
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if pointer.is_null() {
            None
        } else {
            Some(&mut *pointer)
        }
    }
}

unsafe extern "system" fn hotkey_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            // 步骤 1：处理创建期消息。
            WM_NCCREATE => {
                let create = lparam.0 as *const CREATESTRUCTW;
                if !create.is_null() {
                    let app = (*create).lpCreateParams as *mut App;
                    if !app.is_null() {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
                    }
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            // 步骤 2：处理热键、托盘与激活消息。
            WM_HOTKEY => {
                if let Some(app) = state(hwnd) {
                    match wparam.0 as i32 {
                        HOTKEY_CAPTURE => app.start_capture(false),
                        HOTKEY_QUIT => {
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_TRAY => {
                if let Some(app) = state(hwnd) {
                    app.on_tray(lparam);
                }
                LRESULT(0)
            }
            WM_APP_ACTIVATE => {
                if let Some(app) = state(hwnd) {
                    app.notify(
                        &format!("window-cap 已在运行（{} 截图）", app.capture_label),
                        false,
                    );
                }
                LRESULT(0)
            }
            WM_APP_UPDATE_FOUND => {
                if let Some(app) = state(hwnd)
                    && let Some(info) = update::take_pending()
                {
                    app.notify(
                        &format!("发现新版本 {}，可从托盘菜单下载更新", info.version),
                        false,
                    );
                    app.update = Some(info);
                }
                LRESULT(0)
            }
            // 步骤 3：执行延迟截图计时器。
            WM_TIMER => {
                if wparam.0 == TIMER_DELAY
                    && let Some(app) = state(hwnd)
                {
                    let _ = KillTimer(Some(hwnd), TIMER_DELAY);
                    app.do_capture();
                    CAPTURING.store(false, Ordering::SeqCst);
                }
                LRESULT(0)
            }
            // 步骤 4：接收转发命令，并在销毁前清理托盘。
            WM_COPYDATA => {
                if let Some(app) = state(hwnd) {
                    app.on_copy_data(lparam);
                }
                LRESULT(1)
            }
            // 配置文件变化（监听线程投递）：只重载，不覆盖文件。
            WM_APP_CONFIG_CHANGED => {
                if let Some(app) = state(hwnd) {
                    app.reload_config();
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // 先停止监听并释放托盘图标，避免退出后残留。
                if let Some(app) = state(hwnd) {
                    app.watcher = None;
                    app.tray = None;
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// 双击启动（控制台只属于本进程）时隐藏控制台；从终端启动时保留。
fn hide_own_console() {
    unsafe {
        let console = GetConsoleWindow();
        if console.0.is_null() {
            return;
        }
        let mut processes = [0u32; 2];
        let count = GetConsoleProcessList(&mut processes);
        if count == 1 {
            let _ = ShowWindow(console, SW_HIDE);
        }
    }
}
