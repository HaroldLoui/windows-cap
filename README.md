# window-cap

Windows 截图与标注工具，使用 Rust + [`windows-rs`](https://github.com/microsoft/windows-rs) 实现，交互参考 Flameshot。

仓库：<https://github.com/HaroldLoui/windows-cap>

当前版本：**1.0.0**（正式版）。支持 Windows 10/11；65 项单元测试与静态检查通过；整虚拟桌面采集已在双屏混合 DPI 环境验证（2560×1600 @150% + 2560×1440 @100%，5120×1600 / 70 ms）；双屏遮罩交互（工具栏归属屏、跨屏拖动、初始提示标签）已完成人工回归；30 分钟长稳回归通过（200 连拍 + 15 次周期采集，内存 +0.0 MB）；4K/RDP/HDR 仍在兼容性测试中。

![工具栏](docs/images/toolbar.png)

## 功能

- **截图**：全局热键唤起遮罩，拖拽选区，支持移动/缩放选区
- **标注**：画笔、直线、箭头（实心三角）、矩形、椭圆、高亮、文字、马赛克、序号（≥10 自动放大）
- **文字**：透明输入框、长文本自动换行、拖动移动、右下角缩放
- **工具栏**：纯图标两行布局、外部优先放置、hover/tooltip、撤销/重做/复制/保存/关闭
- **放大镜/取色**：选区时跟随鼠标显示像素放大镜与 `#RRGGBB`，按 `C` 复制颜色值
- **贴图 Pin**：截图置顶悬浮，阴影、拖动、Ctrl+滚轮缩放（显示百分比）、复制/保存/关闭
- **长截图**：选区后点“长截图”，向下滚动自动纵向拼接；右侧实时预览、底部“复制/取消”；固定页头/页脚各保留一份
- **输出**：复制到剪贴板（CF_DIB）、PNG 原子写入
- **常驻**：托盘菜单、全局热键、单实例、配置（自动重载）、开机自启、延迟截图
- **截窗口（工具栏入口暂停）**：窗口采集代码保留，`--window` CLI 仍可用于脚本
- **标注增强**：马赛克粗细、荧光笔透明度、箭头粗细、文字字号/背景/双击编辑
- **贴图增强**：不透明度、鼠标穿透、保存目录、关闭全部
- **便携模式**：exe 旁放 `portable.txt`，配置/日志/截图跟随 exe
- **安装/更新**：MSI 按用户安装、GitHub Release 自动检查更新并下载安装
- **设置页**：托盘“设置...”或 `--settings`，卡片布局、热键录制、保存目录、延迟、开机自启开关
- **打包**：一键生成便携 zip 与 MSI

<p>
  <img src="docs/images/annotation-step.png" width="46%" alt="序号标注">
  <img src="docs/images/pin.png" width="46%" alt="贴图操作条">
</p>

![设置页](docs/images/settings.png "暗色设置页")

## 快速开始

### 下载

- GitHub Releases：<https://github.com/HaroldLoui/windows-cap/releases>
- 当前版本：[`v1.0.0`](https://github.com/HaroldLoui/windows-cap/releases/tag/v1.0.0)
  - 便携版 `window-cap-1.0.0-portable.zip`，解压后运行 `window-cap.exe`
  - 安装版 `window-cap-1.0.0.msi`，按当前用户安装（无需管理员）
- 便携包 SHA256：`1f1424c1566341f4a820cccaccac07746eedacb6142adb20c8435b337cfcc596`
- MSI SHA256：`2d8c3b2e8547b539770e5c6ffe77ada68fe46efb2f33f0cf5732d4430aca0f43`

### 从源码构建

需要 Rust 1.85+（edition 2024）：

```powershell
cargo build --release
target\release\window-cap.exe
```

### 便携包

```powershell
powershell -NoProfile -File scripts\package.ps1
```

产物位于 `dist/window-cap-<version>-portable.zip`。

## 使用

启动后常驻托盘，默认热键：

| 操作 | 快捷键 |
|---|---|
| 截图 | `Ctrl+Alt+A` |
| 退出常驻 | `Ctrl+Alt+Q` |

截图流程：

1. 热键唤起遮罩，拖拽选区；
2. 移动鼠标查看放大镜与 `#RRGGBB` 色值，按 `C` 复制颜色；
3. 在工具栏选工具标注，`Ctrl+Z` 撤销；
4. `Ctrl+C` 复制、`Ctrl+S` 保存、`Esc` 取消；
5. 点击工具栏“贴图”按钮把当前结果固定到屏幕最上层；
6. 点击“长截图”后向下滚动页面，右侧实时预览自动拼接；点“复制”保存长图。

长截图每 80ms 抓帧，手动向下滚动时自动纵向拼接。出现重叠不足或匹配不明确的提示时，回到上一次成功拼接的位置，再小步向下滚动。复制会保存已连续拼接的部分。识别到固定页头、页脚时各保留一份。最大高度在 `[capture] long_max_height` 配置（`-1` 不限）。

贴图窗口：左键拖动、`Ctrl+滚轮`缩放、`Enter`/`Ctrl+S` 保存、`Ctrl+C` 复制、`Esc`/双击关闭，外侧操作条也可点击。

### 安装与更新

- **MSI**：Releases 中的 `window-cap-<version>.msi` 按当前用户安装到 `%LOCALAPPDATA%\Programs\window-cap`，开始菜单创建快捷方式，不需要管理员权限。
- **自动更新**：常驻启动时每天最多检查一次 GitHub Release；发现新版本后托盘菜单出现“下载更新”，点击即下载 MSI、校验 SHA256 并启动安装，安装完成后自动重启。
- 命令行：`--check-update` 只检查；`--download-update` 检查并下载安装。

### 命令行

Release 版本为无控制台 GUI 程序，CLI 输出写入日志：`app.log` 全量、`app-warn.log` 警告及以上、`app-error.log` 错误；日志按天归档，最多保留 3 天。开发构建（`cargo run`）同时输出到控制台。

```powershell
window-cap.exe                 # 常驻
window-cap.exe --settings      # 打开设置窗口
window-cap.exe --once          # 立即截图一次后退出
window-cap.exe --capture --region 100,100,400,300 --output shot.png
window-cap.exe --longshot --region 100,100,400,300 --output long.png
window-cap.exe --reload-config # 通知常驻实例重新加载配置
window-cap.exe --open-config   # 用记事本打开配置文件
window-cap.exe --check-update  # 检查 GitHub Release 是否有新版本
window-cap.exe --download-update # 检查、下载并启动 MSI 更新
window-cap.exe --selftest      # 环境/采集/剪贴板/落盘自检
```

完整参数：`window-cap.exe --help`（输出同样写入 `app.log`）。日志目录：`%LOCALAPPDATA%\window-cap\logs`。

## 配置

路径：`%APPDATA%\window-cap\config.toml`（首次运行自动生成）。  
便携模式：exe 旁放一个 `portable.txt`，配置、日志和相对保存目录都跟随 exe，不写 `%APPDATA%` / `%LOCALAPPDATA%`。

```toml
[hotkey]
capture = "Ctrl+Alt+A"
quit = "Ctrl+Alt+Q"

[output]
save_dir = "Pictures/Screenshots"

[capture]
delay_ms = 0
long_max_height = 10000
clipboard_clear_seconds = 0

[update]
check_on_start = true
```

修改保存后常驻实例会自动重载（约 1 秒）；也可用 `window-cap.exe --reload-config` 手动触发。

## 文档

- [开发文档](docs/开发文档.md)：模块职责、功能 → 代码索引、关键流程
- [更新日志](CHANGELOG.md)
- [已知问题](docs/known-issues.md)
- [实施进度](docs/progress.md)
- [待办清单](docs/待办.md)
- [Beta 回归报告](docs/Beta回归.md)
- [兼容性](docs/兼容性.md)

## 开发

```powershell
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --once
```

发布前跑长稳回归（详见 [docs/长稳回归.md](docs/长稳回归.md)）：

```powershell
powershell -NoProfile -File scripts\soak-24h.ps1 -Hours 0.5
```

代码约定见[开发文档](docs/开发文档.md)。核心目录：

```
src/app         常驻、托盘、热键、配置、单实例
src/capture     屏幕采集、Frame/Rect
src/annotate    标注模型与 GDI+ 渲染
src/ui          遮罩、选区、工具栏、文字、贴图
src/output      PNG / 剪贴板
```

## 状态与路线

- ✅ 基础截图、标注、工具栏、文字、贴图、常驻
- ✅ 双屏混合 DPI 环境整虚拟桌面采集（v0.10.0，5120×1600 / 70 ms）
- ✅ 双屏遮罩交互回归（v0.10.1，工具栏归属屏、跨屏拖动、初始提示标签）
- ✅ 长稳回归 30 分钟（v0.10.2，200 连拍 + 15 次周期采集）
- ✅ 放大镜 + 像素取色（v0.11.0，选区放大镜、`C` 复制色值）
- ✅ 长截图（v1.0.0，拼接重写 + 右侧预览 + 贴图同款按钮条）
- ✅ MSI 安装包 + 自动更新（v0.12.0，按用户安装、SHA256 校验）
- ⏳ 4K/RDP/HDR/独占全屏兼容性（无目标环境，暂缓）

## 贡献

欢迎 Issue / PR。提交前请运行 `cargo fmt`、`cargo clippy --all-targets -- -D warnings`、`cargo test`，并保持注释风格：文件/函数一句话说明职责，长函数用简短步骤注释。

## 许可证

MIT，见 [LICENSE](LICENSE)。
