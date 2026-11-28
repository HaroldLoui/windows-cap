# 更新日志

版本号遵循语义化版本；预发布阶段使用 `-beta.N`。更早的迭代细节见 [docs/progress.md](docs/progress.md)。

## [0.12.0] - 2026-11-28

长截图、MSI 安装包与自动更新。

### 新增

- **长截图**：选区后点工具栏“长截图”，隐藏遮罩、显示不抢焦点的悬浮控制条；手动滚动后点“继续抓帧”，灰度 SAD 自动找纵向重叠并拼接；`[capture] long_max_height` 限制最大高度（`-1` 不限），检测到固定页头/页脚时提示可能重复
- **MSI 安装包**：WiX 按用户安装到 `%LOCALAPPDATA%\Programs\window-cap`，开始菜单快捷方式，无需管理员；`scripts\package-msi.ps1` 一键构建
- **自动更新**：常驻启动每天最多检查一次 GitHub Release；发现新版本后托盘菜单出现“下载更新”，下载 MSI、校验 SHA256 后调用 msiexec 安装并重启
- CLI `--check-update` / `--download-update`：检查更新、检查并下载安装

### 验证

- `cargo test`：56 passed
- 长截图真机 E2E：700×480 选区、两次滚动 350 像素，输出 700×1180 PNG，与理论高度一致
- MSI：静默安装、开始菜单快捷方式、运行 `--version`、静默卸载均通过
- 自动更新演练：0.11.0 旧二进制检查到 0.12.0，下载 MSI（含 GitHub 重定向）、SHA256 校验、静默安装成功；测试副本已卸载

## [0.11.0] - 2026-11-15

放大镜/取色、托盘精简与配置监听。

### 新增

- **放大镜 + 像素取色**：选区时跟随鼠标显示 15×15 像素放大视图（8×DPI 缩放）、中心十字与 `#RRGGBB` 色值；按 `C` 复制颜色值（标签短暂显示“已复制”）
- 配置文件监听：常驻实例自动重载 `config.toml`（约 1 秒）；非法文件保留当前配置并提示，不覆盖用户文件
- CLI `--reload-config`：通知常驻实例重新加载配置（无常驻实例时返回非 0）
- CLI `--open-config`：用记事本打开配置文件

### 变更

- 托盘菜单精简：移除「上次选区截图」「重新加载配置」「打开配置文件」，只保留截图、延迟截图、设置、开机自启与退出
- 移除「上次选区截图」功能：`--capture --last`、`capture.last_region` 一并删除，截图不再写入配置文件

### 验证

- `cargo test`：45 passed（新增放大镜几何/取色、配置指纹、非法配置不覆盖、托盘菜单、CLI 新参数等 9 项）
- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`：通过
- 真机检查：放大镜/十字/色值标签显示正常；改 `config.toml` 后约 3 秒内自动重载；非法配置不覆盖文件、不生成 `.bak`；`--last` 被拒绝；无常驻实例时 `--reload-config` 退出码 1
- 2 分钟长稳回归：PASS；20 连拍 GDI/USER +0、内存 +0.0 MB；2 次周期采集 26.6 / 27.9 ms，常驻 11.1 MB
- 便携包：`window-cap-0.11.0-portable.zip`，SHA256 `5fa6266bc6043f15965c8aa9f547e1d5d79f4cda810baa903e40292037545db1`

## [0.10.2] - 2026-11-15

崩溃诊断、长稳回归与文档收尾。

### 新增

- 崩溃诊断：panic 钩子写入 `app-error.log` 与 `last-crash.txt`（线程、位置、backtrace），不依赖日志锁；常驻模式启动时检测上次异常退出并记录
- 长稳回归脚本 `scripts/soak-24h.ps1` 与检查表 [docs/长稳回归.md](docs/长稳回归.md)：24 h 常驻 + 周期采集 + 连拍，输出 CSV 与 PASS/FAIL 结论

### 修复

- `scripts/soak-24h.ps1` 补 UTF-8 BOM：Windows PowerShell 5.1 默认按 ANSI 读取无 BOM 脚本，中文注释会导致解析失败
- 文档同步：README 双屏回归状态与版本、`progress.md` 后续列表、`known-issues.md` 与待办的版本号

### 验证

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`：通过
- `cargo test`：36 passed（新增 3 项崩溃诊断测试）
- 2 分钟预跑（20 连拍 + 2 次周期采集）：PASS
- 30 分钟长稳回归（200 连拍 + 15 次周期采集）：PASS；GDI/USER +0、内存 +0.0 MB，采集 25.6–31.7 ms，常驻内存 11.2 MB
- 便携包：`window-cap-0.10.2-portable.zip`，SHA256 `6297d6ac80645ec4d4cb1a6b1db6d48a250450e6545234a12b453e8a182a07aa`

## [0.10.1] - 2026-11-05

双屏 / 混合 DPI 交互修复（办公机 2560×1600 @150% + 2560×1440 @100%，副屏偏移 (2560, 160)）。

### 修复

- 工具栏按选区所属屏（重叠面积最大）布局，并换算回遮罩客户区坐标：修复副屏框选时工具栏画回主屏、尺寸偏小、点击命中偏移，以及跨屏拖动时“莫名变小”
- 工具栏改为选区确认（鼠标抬起）后才出现，即使空白处拖出选区也不会提前出现，行为与微信截图一致
- 遮罩刚出现时的“拖拽选择区域”提示标签按鼠标所在屏居中，并限制在该屏内，不再压在屏幕缝隙或落进副屏上方的无显示区域
- 文字标注与界面字体按所在屏 DPI 创建并缓存，跨屏字号一致；退出时统一释放字体句柄
- 选区手柄命中容差仍按客户区像素（不随 DPI 缩放），保持原有手感

### 重构

- `drag` / `text_drag` 合并为 `Drag` 枚举；7 个鼠标形状 `HCURSOR` 字段合并为 `Pointer` 枚举（`Pointer::handle()` 内 `LoadCursorW`）
- 新增 `VirtualScreen::as_rect`、`SelectionState::confirmed_rect`、`Toolbar::scale` / `Toolbar::translate`、`largest_overlap_monitor`

### 验证

- `cargo test`：33 passed / 0 failed（新增 5 项：`confirmed_rect`、`overlap_area`、`host_monitor`、`translate`、`largest_overlap_monitor`）
- `cargo clippy --all-targets -- -D warnings`：无警告；`cargo fmt --check`：通过
- `--overlay-selftest 5`：5/5 次确认（预热 3 次），平均 176.9 ms/次；GDI 15→15、USER 5→5、内存 45.5→45.5 MB
- 办公机双屏人工回归：工具栏归属屏正确、跨屏拖动尺寸稳定、初始提示标签落在鼠标所在屏
- 便携包：`window-cap-0.10.1-portable.zip`（591,503 字节），SHA256 `5497ed6453f1a43e16bf6e3f0fe4295a76f0d70ef8472c107064fce983e1efc0`

### 说明

- 4K / RDP / HDR / 三屏以上 / 运行中 DPI 变化未验证，见 [known-issues](docs/known-issues.md)

## [0.10.0] - 2026-11-04

首个正式版（GA）。功能与 `v0.10.0-beta.12` 一致，本次发布补齐发版文档与环境验证。

### 新增

- `docs/known-issues.md`：已知问题与未验证环境
- `docs/兼容性.md`：新增双屏 + 混合 DPI（2560×1600 @150% + 2560×1440 @100%）采集验证记录
- `CHANGELOG.md`

### 验证

- `cargo test`：28 passed / 0 failed
- `cargo clippy --all-targets -- -D warnings`：无警告
- `cargo fmt --check`：通过
- 整虚拟桌面采集：5120×1600，GDI，70.34 ms；主/副屏几何正确，无镜像/错位
- `--soak 200`：15.8 s 完成，GDI +0、USER +0、内存 +0.0 MB（39.1 MB）
- 便携包：`window-cap-0.10.0-portable.zip`（572,473 字节，4 个文件），SHA256 `3e69cc57f02108050409599b4d26fa0621f4518e92157afa2f21a86cdfe1eea7`

### 说明

- 遮罩/标注/贴图/设置页主流程回归沿用 `v0.10.0-beta.12`（家用单屏 96 DPI）结果
- 4K / RDP / HDR / 独占全屏 / 跨屏 UI 交互仍未验证，见 [known-issues](docs/known-issues.md)

## [0.10.0-beta.12] - 2026-10-29

- UI kit 收尾：window 注册/状态/`take_state`、字体创建、toolbar 文字、overlay/pin 文本与颜色全部走 kit
- Beta 回归通过（自动化 + 主流程），便携包 559 KB

## [0.10.0-beta.11] - 2026-10-28

- UI kit 第二期：toolbar 形状原语下沉 `kit::shapes`，overlay/pin 提示文字与颜色统一

## [0.10.0-beta.10] - 2026-10-28

- 设置页输出区对齐、toggle 重绘修复（去文字、焦点框不覆盖）

## [0.10.0-beta.9] - 2026-10-28

- UI kit 1b + 设置页重设计：卡片布局、热键录制器、自绘 toggle、DWM 圆角、常驻联动

## [0.10.0-beta.8] - 2026-10-27

- 设置页暗色重绘：DWM 暗色标题栏、深色背景、自绘按钮、EDIT/复选框暗色主题

## [0.10.0-beta.7] - 2026-10-27

- 设置页 GUI：托盘「设置...」/ `--settings`，可编辑热键、保存目录、延迟、开机自启

## [0.10.0-beta.6] - 2026-10-25

- 无控制台：release 改为 GUI 子系统，CLI 输出写入 `app.log` / `app-warn.log` / `app-error.log`
- 日志系统：按级别拆分日志、按天归档、保留 3 天
- 首个 GitHub Release（便携 zip，560 KB）

## [0.10.0-beta.3 ~ beta.5] - 2026-10-25

- 贴图操作条改为工具栏同款图标按钮，按图标包围盒修正居中
- 全量注释整理、开发文档、README / LICENSE、推送 GitHub
- release 改 GUI 子系统，CLI 输出统一写日志

## [0.10.0-beta.1] - 2026-10-25

- 首轮 Beta 回归通过，报告见 [docs/Beta回归.md](docs/Beta回归.md)

## [0.9.3] - 2026-10-25

- 贴图外侧操作条：复制/保存/关闭按钮，`Enter` / `Ctrl+C` 快捷键

## [0.9.2] - 2026-10-25

- 贴图缩放时显示百分比提示，约 1 秒自动消失

## [0.9.1] - 2026-10-25

- 贴图逐像素柔和阴影、外侧提示条，取消托盘通知

## [0.9.0] - 2026-10-25

- 置顶贴图窗口：拖动、`Ctrl+滚轮`缩放、复制/保存/关闭、多张并存

## [0.8.0] - 2026-10-24

- 实心三角箭头；序号两位数按位数放大；工具栏 tooltip；文字输入框拖动/缩放/换行

## [0.7.1] - 2026-10-24

- 选区手柄按方向显示缩放光标；工具栏分隔线按行高

## [0.7.0] - 2026-10-24

- 工具栏重绘：纯图标两行布局、外部优先放置、hover/active/disabled、DPI 缩放

## [0.6.2] - 2026-10-24

- 长文本输入不覆盖旧文字；输入框 3 行；导出自动换行

## [0.6.1] - 2026-10-21

- 文字输入框背景透明

## [0.6.0] - 2026-10-21

- 上次选区、第二实例参数转发、便携 zip、兼容性文档

## [0.5.2] - 2026-10-21

- 移除 8 ms 节流，事件驱动立即重绘

## [0.5.1] - 2026-10-21

- 大选区拖动去掉每帧重裁剪

## [0.5.0] - 2026-10-21

- 托盘、配置、单实例、开机自启、延迟截图、clap CLI

## [0.4.1] - 2026-10-21

- 选区移动内容跟随、文字输入框样式与实时字号

## [0.4.0] - 2026-10-21

- 标注引擎、工具栏、文字、合成缓冲（修闪烁）

## [0.3.0] - 2026-10-21

- 热键、遮罩、选区创建/移动/缩放

## [0.2.0] - 2026-10-21

- 工程骨架、Spike 预研、GDI 采集与输出闭环
