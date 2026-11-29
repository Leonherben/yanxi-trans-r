# AGENTS.md — 言蹊翻译 (yanxi-trans-r)

Rust 2024 Edition（MSRV 1.85+）超轻量划词翻译桌面工具，构建为单一可执行文件 `yanxi`（已移除早期独立的 `yanxi-cli` 与 `src/bin/yanxi-gui.rs`）。支持双平台运行：**Linux（X11 / XWayland）** 与 **Windows**。

## 1. 协作工作流

- **先设计、后执行（中大型改动）**：涉及多文件联动、架构调整、界面交互改版、配置/缓存格式变更，或需求存在多种合理实现时，先给出简短方案（改动文件、核心思路、风险点与验证方式），确认后再动手修改。
- **直接执行（小而明确的改动）**：单点 Bug 修复、文案调整、补充单测或清晰的小改动可直接修改并验证。
- **先读后改、控制改动面**：修改前先阅读目标模块与调用方，保持改动聚焦当前任务，不做无关重构或顺手格式化无关文件（禁止全仓顺手 `cargo fmt --all` 破坏 `git blame`）。
- **遇到分歧主动确认**：当 UX 取舍或需求边界不明确时，先简要提问澄清，不要自行猜测。
- **以实测结果收尾**：每次代码修改完成后运行 `cargo check --all-targets`、`cargo test` 与 `cargo clippy --all-targets -- -D warnings`，回复中只陈述实际观察到的文件、改动和命令结果，明确标注未测试项或被跳过的用例。

## 2. 目录结构与分层约束

```text
src/
├── main.rs                    # 唯一二进制入口 yanxi（支持 --version/--help/--hidden/--toggle/--translate-*/--history）
├── lib.rs                     # 库根模块导出
├── config.rs                  # 配置读写（~/.config/yanxi/config.json）、schema_version 0->1 迁移、主题/字号与回退引擎
├── cache.rs                   # SQLite 缓存（~/.local/share/yanxi/cache.db，WAL 模式）
├── models.rs                  # 请求/结果模型及 PDF 跨行英文断词修复
├── single_instance.rs         # 单实例锁与 IpcCommand 多指令协议（Unix Socket / Windows Named Pipe）
├── tts.rs                     # 英语发音（有道/百度/Google 回退）与流式/临时文件播放
├── translator/                # 翻译后端（微软免 Key / OpenAI 兼容接口）
├── selection/                 # 选区监听（Linux X11 PRIMARY / Windows UIA）、Wayland wl-paste 兜底、全局热键
└── gui/
    ├── mod.rs                 # 启动装配 run_gui() / run_gui_with_options()、单实例/热键/托盘接线、eframe 入口
    ├── ipc.rs                 # CLI 参数解析、StartupOptions、冷启动预抓词与运行时 IpcCommand 分发
    ├── controller.rs          # 异步事件循环 handle_worker_events()、TranslationJob、失败自动回退与 perform_translation()
    ├── state.rs               # SharedPopupState、GuiCommand 与 Pin 几何状态机
    ├── popup.rs               # PopupApp 骨架、eframe::App::logic、PostRenderOps 与几何校验/路由
    ├── fonts.rs               # CJK 字体探测与 skrifa charmap 字形校验
    ├── views/                 # 纯 egui 视图层（严禁直接引入平台 API、ksni 或 rusqlite）
    │   ├── mod.rs             # 通用控件、HeaderBar 与测试辅助
    │   ├── theme.rs           # ThemePalette（跟随系统/浅色/深色）、字号比例缩放与 egui Visuals 同步
    │   ├── markdown.rs        # 零依赖轻量 Markdown LayoutJob 渲染器
    │   ├── translator.rs      # 主翻译双栏/纯译文视图（Markdown 译文、回退提示、微软重试）与布局测试
    │   ├── history.rs         # 本地翻译历史与收藏视图及布局测试
    │   └── settings.rs        # 设置页视图（服务商、主题/字号、开机自启、失败回退）与布局测试
    └── platform/              # 原生窗口、自启与托盘隔离层
        ├── mod.rs             # WindowMoveRequest<H>、ScreenMetrics、TrayCallbacks 及跨平台统一外观函数
        ├── autostart.rs       # 双平台开机自启（Linux XDG .desktop / Windows HKCU Run 注册表）
        ├── x11_window.rs      # #[cfg(target_os = "linux")] X11 窗口控制实现
        ├── win32_window.rs    # #[cfg(windows)] Win32 窗口/DPI/显示器/坐标辅助
        ├── tray_linux.rs      # #[cfg(target_os = "linux")] Linux SNI 系统托盘（ksni + png）
        └── tray_win32.rs      # #[cfg(windows)] Windows 原生系统托盘
```

- **视图层平台零依赖**：`src/gui/views/` 严禁引用 `x11rb`、`windows` crate、`ksni`、`rusqlite`，严禁出现 `#[cfg(windows)]` 或 `#[cfg(target_os = "linux")]` 窗口句柄分支；所有原生窗口/托盘调用统一收口于 `src/gui/platform/`，所有 SQLite 读写经 `GuiCommand` 与 `controller.rs` 调度。
- **非现行归档**：`revision-0.5.5/`、`verification-0.5.5/` 为本地历史归档（已 `.gitignore`），非现行源码。

## 3. 构建与验证命令

- **静态检查与单测**：
  - `cargo check --all-targets`
  - `cargo test`（常规单测可离线运行；3 个 `#[ignore]` 用例分别依赖外部 X11 夹具、外网访问或音频输出设备）
  - `cargo clippy --all-targets -- -D warnings`（禁止使用 `#[allow(clippy::...)]` 掩盖警告）
- **发布构建**：`cargo build --release` 或 `./build.sh`（除非明确要求，不执行 `./install.sh`）。
- **隔离验证**：手动运行 `yanxi` 验证时，必须通过临时 `HOME` 或 `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_RUNTIME_DIR` 隔离环境，不读取或污染用户真实的 `~/.config/yanxi/` 与付费 API Key。

## 4. 架构与数据不变量

- **Win32 防死锁与异步卸载**：完整保留 `eframe::App::logic` + `PostRenderOps` 延迟 Win32 操作机制（不在持有 `SharedPopupState` 互斥锁期间直接调用阻塞式 Win32 HWND API）及热键取词卸载出原生回调线程的机制。
- **跨平台条件编译**：`.github/workflows/ci.yml` 会同时检查并构建 `ubuntu-24.04` 与 `windows-latest`，平台隔离宏统一使用 `#[cfg(target_os = "linux")]` 与 `#[cfg(windows)]` / `#[cfg(not(windows))]`；Linux 在 Wayland 会话下仍依赖 X11/XWayland 完成选区、热键与窗口定位。
- **界面与选区红线**：服务商与密钥配置留在设置页，不放回主界面；选区长度按 Unicode 字符数（`chars().count()`）计算；X11 窗口按本进程窗口 ID 绑定，避免按窗口标题误匹配。
- **数据与安全红线**：
  - `config.json` 在 Unix 下保持 `0o600` 权限，通过 `schema_version` 与 `AppConfig::parse_and_migrate()` 执行 `0 -> 1` 迁移（由历史布尔值反推归一化 `SelectionMode`、钳制 `font_size` 至 `12.0..=20.0`）；解析失败时自动备份 `.json.bak` 且不覆盖原文件，`AppConfig` / `UIConfig` / `ProviderConfig` 新增字段必须使用 `#[serde(default)]`。
  - CLI IPC 协议：`SingleInstance` 支持 `IpcCommand`（`ACTIVATE`、`TOGGLE`、`TRANSLATE_SELECTION`、`TRANSLATE_CLIPBOARD`、`SHOW_HISTORY`）；`--hidden` 在已有实例时不触发唤醒，`--translate-selection` / `--translate-clipboard` 冷启动时必须在创建 `eframe` 窗口前抓取文本（Wayland 下按 `500ms` 超时与字数字节上限安全回退 `wl-paste`）。
  - 引擎自动回退：主引擎失败后在配置 `fallback_provider` 时用回退引擎结果按实际执行引擎名落库，通过 `SharedPopupState::fallback_notice` 展示单次通知，不改变 `cache.db` Schema 与 `TranslationResult` 结构。
  - `cache.db` 使用 `PRAGMA user_version` 进行事务化 Schema 迁移（`0 -> 1` 幂等追加 `is_favorite` 与历史索引），保持 `hash_key` 规则向后兼容并开启 WAL 模式；`put()` 使用 `ON CONFLICT(hash_key) DO UPDATE` 严禁抹除 `is_favorite` 与 `created_at`。
  - SSE 流式输出不变量：`OpenAICompatibleTranslator` 使用 `connect_timeout` + `read_timeout` 与字节级 `SseLineDecoder`（先按 `b'\n'` 切行再 UTF-8 解码）；仅当流完整结束且满足 `is_latest` 时才写入 `cache.db`，被取消或异常中断的半截内容绝不落库。
  - Linux SNI 系统托盘：基于 `ksni` + `png` 纯 Rust 实现，不阻塞 GUI 主线程，在缺少 D-Bus / `StatusNotifierWatcher` 时降级日志并继续运行。
  - TTS 发音：Linux 下 `gst-launch-1.0` 走 stdin 内存管道，其余播放器（`pw-play` / `paplay` / `mpv`）使用 `/dev/shm` 临时文件播完即删；Windows 端使用 `%TEMP%` 临时文件经 `mciSendStringW` 播放后删除。

## 5. 语义化版本规范（SemVer `MAJOR.MINOR.PATCH`）

- **`0.x.y` 阶段（`MAJOR = 0`）**：
  - 升 `MINOR`：引入用户可感知的新特性、新平台能力或破坏性配置/行为契约变更。
  - 升 `PATCH`：纯 Bug 修复、零行为变更的无感重构与工程加固。
  - 预发布验证：涉及跨平台大改动时可使用 `-rc.N` 预发布标签（CI Release 自动识别含 `-` 的 tag 为 prerelease）。
- **`1.0.0` 毕业门槛**：双平台核心能力闭环、配置与缓存引入显式版本迁移机制、核心特性稳定且无 P0/P1 回归。
