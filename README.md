# 言蹊翻译 (Yanxi-Trans-R)

> 版本 **0.7.0**，新增 **主题切换与字号缩放（跟随系统 / 浅色 / 深色）**、**引擎失败自动回退与微软一键重试**、**轻量级 Markdown 译文排版**、**双平台开机自启**、以及 **CLI IPC 动作指令与 Wayland `wl-paste` 选区兜底**。
>
> *前序版本（0.5.9 ~ 0.6.0）*：本地历史收藏、OpenAI 兼容 SSE 流式输出与打断、Linux SNI 托盘、GUI 三层拆分与双平台 CI 门禁。

<div align="center">

<img src="assets/icon.svg" alt="言蹊翻译 Logo" width="96" height="96" />

[![CI](https://github.com/Leonherben/yanxi-trans-r/actions/workflows/ci.yml/badge.svg)](https://github.com/Leonherben/yanxi-trans-r/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20Windows-brightgreen.svg)]()
[![Rust Version](https://img.shields.io/badge/Rust-1.85%2B-orange.svg)]()

**言蹊翻译 (Yanxi-Trans-R)** 是一款使用纯 Rust 打造的超轻量、极速跨平台划词翻译悬浮窗工具。  
由原有 Python/PySide6 版本（[yanxi-trans](https://github.com/Leonherben/yanxi-trans.git)）重构演进而来，追求极致的启动响应、超低内存开销以及开箱即用的免配置体验。

</div>

---

## 🌟 核心特性

- ⚡ **极致轻量 & 零依赖**：单文件原生纯 Rust 可执行程序 `yanxi`，无需 Python 环境及 Qt/PySide6 依赖库。
- 🪟 **原生桌面极简悬浮弹窗**：基于 `eframe`/`egui` 打造，支持 **浅色 / 深色 / 跟随系统** 主题与 `12`–`20 px` 译文字号无级调节；默认「按需划词」模式（平时划选静默不打扰，`Alt+Q` 唤醒后划选连续翻译，点空白处自动收起），同时支持「划选翻译」与「手动模式」。
- 📌 **图钉置顶与顺滑拖拽**：未 Pin 时为普通窗口层级，点击外部或失焦自动收起；开启 Pin 后真正置顶（`AlwaysOnTop`）并固定位置与尺寸，重启自动恢复。
- 🎯 **零轮询全局取词与 CLI IPC 控制**：Linux 基于 X11 XFixes 事件驱动、Windows 支持 UIA 优先与剪贴板回退；支持 `--toggle` / `--translate-selection` / `--translate-clipboard` / `--history` / `--hidden` CLI 动作指令与 Wayland `wl-paste` 兜底，方便桌面快捷键直接调用。
- 🌐 **微软官方免 Key 极速通道 + 兼容大模型（SSE 流式 + 失败自动回退）**：开箱即用走微软网页通道（支持音标与自动语种识别），并在设置页内支持 DeepSeek、OpenAI、智谱 GLM、本地 Ollama 等任意 OpenAI 兼容接口；支持 SSE 流式输出、轻量 Markdown 译文渲染（标题/列表/加粗/代码块，纯文本复制不变），并可开启主引擎失败自动回退微软及「用微软翻译重试」。
- 🚀 **双平台开机自启**：设置页一键开启自启（Linux 自动生成 `.desktop --hidden`，Windows 写入当前用户注册表 `Run` 项，无需管理员权限）。
- 📄 **学术双栏 PDF 跨行断词自动修复**：自动合并双栏论文复制产生的连字符跨行断词（如 `convo-\n lutional` → `convolutional`）。
- ⭐ **毫秒级 SQLite 本地缓存与历史收藏**：命中翻译 ~0ms 响应，支持浏览历史记录、关键词搜索、星标收藏与仅清空非收藏条目。
- 🔔 **双平台原生系统托盘**：Windows 原生托盘与 Linux 纯 Rust SNI 托盘菜单统一对齐（显示/隐藏、选词模式切换、翻译历史、设置、退出）。

---

## 🚀 快速上手

### 1. 环境依赖（Linux X11 / XWayland）

> 提示：Linux 下划词监听、全局热键与窗口定位依赖 X11 / XWayland；若在 Wayland 会话下遇到窗口或取词异常，可通过 `WINIT_UNIX_BACKEND=x11 yanxi` 启动。Linux 系统托盘基于 Freedesktop/KDE SNI（StatusNotifierItem），KDE / XFCE / Waybar 等原生支持；GNOME 桌面需启用 `AppIndicator and KStatusNotifierItem Support` 扩展（无托盘宿主时程序仍可正常以无托盘模式运行）。

运行时可选依赖：

- `wl-clipboard`（`wl-paste`）：Wayland 桌面下通过 `yanxi --translate-selection` / `--translate-clipboard` 抓取选区/剪贴板（强烈推荐 Wayland 用户安装）
- `xsel`：部分应用不按 ICCCM 返回选区时的回退取词（可选）
- GStreamer（`gst-launch-1.0`）、PipeWire（`pw-play`）、PulseAudio（`paplay`）、`mpv` 任一即可用于发音
- 中文字体：Noto Sans CJK、文泉驿、HarmonyOS Sans 等任意系统中文字体

### 2. Wayland / 自定义快捷键 CLI 工作流

在纯 Wayland 合成器（如 GNOME Wayland、Hyprland、Sway、KDE Wayland）中，全局热键建议在桌面/合成器快捷键设置中直接绑定 `yanxi` CLI 动作指令：

```bash
# 推荐：开机或登录时静默常驻后台（如已有实例则不会重复弹出窗口）
yanxi --hidden

# 绑定全局快捷键：抓取当前选区（X11 PRIMARY 或 Wayland wl-paste --primary）并立即翻译
yanxi --translate-selection

# 绑定全局快捷键：抓取剪贴板文本并翻译
yanxi --translate-clipboard

# 绑定全局快捷键：切换悬浮窗显示/隐藏，或直接打开翻译历史页
yanxi --toggle
yanxi --history
```

构建依赖（Debian/Ubuntu）：

```bash
sudo apt install build-essential pkg-config libx11-dev libxkbcommon-dev \
  libgl1-mesa-dev xsel gstreamer1.0-tools fonts-noto-cjk
```

Fedora：

```bash
sudo dnf install gcc make pkg-config libX11-devel libxkbcommon-devel \
  mesa-libGL-devel xsel gstreamer1-plugins-base google-noto-sans-cjk-fonts
```

### 3. 构建与安装

```bash
git clone https://github.com/Leonherben/yanxi-trans-r.git
cd yanxi-trans-r
bash build.sh      # 检查依赖并 cargo build --release
bash install.sh    # 安装 ~/.local/bin/yanxi、应用图标与桌面快捷方式
```

安装后可直接从开始菜单点击「言蹊翻译」或运行 `yanxi` 启动，按 `Alt + Q` 呼出/收起悬浮窗。首次使用默认走微软免 Key 通道；如需切换大模型，点击右上角 `⚙` 进入设置页填写 API Key。

---

## ⚙️ 配置文件与存储位置

言蹊遵循现代桌面标准规范存储配置与缓存数据：

- **配置文件**: `~/.config/yanxi/config.json`
- **缓存数据库**: `~/.local/share/yanxi/cache.db` (或 `~/.config/yanxi/cache.db`)

配置示例：
```json
{
  "active_provider": "microsoft",
  "target_lang": "zh-CN",
  "providers": {
    "microsoft": {
      "name": "microsoft",
      "provider_type": "microsoft",
      "base_url": "https://cn.bing.com",
      "api_key": "",
      "model": "",
      "timeout_seconds": 10.0,
      "system_prompt": ""
    },
    "deepseek": {
      "name": "deepseek",
      "provider_type": "openai_compatible",
      "base_url": "https://api.deepseek.com/v1",
      "api_key": "sk-...",
      "model": "deepseek-chat",
      "timeout_seconds": 15.0,
      "system_prompt": "You are a professional translator. Translate naturally and concisely."
    }
  }
}
```

---

## 📄 开源许可证

本项目基于 [MIT License](LICENSE) 开源发布。
