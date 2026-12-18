# AutoGUI 研发路线图（Windows 优先 · Codex/MCP 底座）

本路线图围绕 **方案 A（Tauri v2 + 纯 Rust 核心）** 编排，按 **“先让 Codex 通过 MCP 在 Windows 上安全、稳定地后台操控桌面，再补齐伴侣 UI、本地快路径与多端适配”** 的顺序推进。

---

## 前置开发环境检查（本机 Windows）

在进入 M1 编码前，当前机器已具备 `Node v26.14`、`Git 2.56`、`codex-cli 0.177` 与 `Visual Studio 2017 Community`，还需准备：

1. **安装 Rust 工具链**（建议固定稳定版 + `clippy`/`rustfmt`）：
   ```powershell
   winget install Rustlang.Rustup
   # 安装后重开终端，确认：
   rustc --version
   cargo --version
   ```
   > 2026-12-17 进展：已通过 `rustup-init` 安装 `rustc/cargo 1.100.1`（`x86_64-pc-windows-msvc`，minimal + clippy + rustfmt），并验证 VS 2017 链接器（14.16）+ Windows SDK 10.0.17763 可正常编译链接 `windows 0.58`。
2. **确认 MSVC 链接器与 Windows 10/11 SDK**（`windows` crate 编译 WGC / COM UIA 所需）：
   - 若 VS 2017 的 Windows SDK 版本偏旧（早于 10.0.19041），建议安装 **Visual Studio 2022 Build Tools**（勾选“使用 C++ 的桌面开发”与 Windows 11 SDK）。
   - 实测 VS 2017 + SDK 10.0.17763 已足够完成 M1 全部编译与运行。
3. **长路径避坑**（Windows Cargo 编译 `windows-rs` 常见坑）：
   - 若遇到 `LNK1104` 路径超过 260 字符，可在当前会话设置 `$env:CARGO_TARGET_DIR = "C:\ag_t"`。

---

## M1：协议固化 + Rust 核心安全门 + Windows 原生后台闭环 + MCP 首版（已完成，2026-12-17）

**里程碑目标**：`codex-cli` 能直接挂载 `autogui mcp`，对 Windows 演示应用（`FixtureApp`）完成“列表发现 -> Private 绑定 -> 读取无障碍树 -> 后台无鼠标输入并点击 -> 密码框零泄露 -> 双击 Esc 急停”全链路闭环。

### 关键任务
- [x] **Workspace 与协议层**：初始化 `Cargo.toml` Workspace，落地 `autogui-protocol`（强校验对齐 `protocol/v1/schema.json`，含 13B `>BdI` 帧头与 schema 枚举一致性测试）与 `autogui-dsl`（`press #N`、`type #N "..."`、`click`、`scroll`、`wait`、`focus`、`keydown/keyup`、快捷键规范化与长度/控制字符/坐标边界校验）。
- [x] **安全门与状态机**：落地 `autogui-safety`（模式门禁、高危名称/快捷键分级、`Held` 键状态机、双击 `Esc` 检测、指针容差）与 `autogui-core`（`OsBackend` Trait + 全量 `FakeBackend` + 审批协调 `ApprovalHub` + 六时钟 JSONL 记录器）。
- [x] **Windows 原生后端（`autogui-os-windows`）**：
  - `winlist`：`OpenProcess` + `GetProcessTimes` + `QueryFullProcessImageNameW` + `EnumWindows`（过滤 `DWMWA_CLOAKED`/系统壳窗口，禁止绑定 `WindowsTerminal.exe`）。
  - `capture`：`Windows.Graphics.Capture` + D3D11 Staging 回读 + JPEG 编码（最大宽 1920 缩放；持续会话复用；Private 私有窗口按 UIA `IsPassword` 边界帧级涂黑，扫描失败 fail-closed）。
  - `uia`：原生 COM `IUIAutomation` 单次 `CacheRequest`（仅结构属性，绝不缓存/读取 Value），强制校验 `IsPassword`；支持 `InvokePattern` / `TogglePattern` / `SelectionItemPattern` / `ExpandCollapsePattern` / `ValuePattern.SetValue` / `SetFocus`；执行前二次复核 `CurrentIsEnabled/IsPassword/BoundingRectangle`。
  - `drive` & `hooks`：`SendInput`（`EVENT_TAG` + 15ms 逐字符节流 + 修饰键释放）+ 独立线程 `WH_KEYBOARD_LL`/`WH_MOUSE_LL` 监听双击 `Esc` 与人手接管；`PostMessage` 后台滚轮。
  - `roi`：点击前/后 `96x96` 像素差分校验器（延迟 WGC 会话裁剪取样；本机 GDI BitBlt 被会话拒绝，见下方说明）。
- [x] **MCP Server（`autogui-mcp`）**：实现 `stdio` 与 `127.0.0.1` Bearer Token HTTP，首批上线 `gui_list_windows`、`gui_bind_session`、`gui_observe`、`gui_ax_query`、`gui_act`、`gui_stop`；附带环回审批控制台（`autogui pending` / `autogui approve`）。
- [x] **Win32 FixtureApp 与 E2E 测试**：`autogui fixture-app` 含普通文本框、密码框（预置哨兵值）、Save / Send message / Delete file / No effect 按钮、状态标签与禁用控件；`scripts/e2e_mcp.mjs`、`scripts/e2e_codex.mjs` 全链路通过。

### 验收标准（DoD）
1. [x] `cargo test --workspace` 在 Fake Backend 下 100% 通过，`cargo clippy --workspace --all-targets -- -D warnings` 零警告。
2. [x] `FixtureApp` 后台测试中：按钮成功触发（状态标签更新为 `Status: Saved ...`）、密码框哨兵值从未出现在 AX 输出/结果/六时钟日志/审批输出中、未触发任何 `SendInput` 坐标路径（后台测试通过 `FakeBackend` 断言鼠标坐标零位移、前台窗口不变）；`No effect` 按钮触发 `roi_unchanged_abort` 并阻断后续步骤。
3. [x] 本机 `codex-cli 0.177.4` 通过 `-c mcp_servers.autogui.*` 挂载 `autogui mcp` 后，实际完成窗口发现、私有绑定、AX 查询、后台写入（`ax-value`）与人工审批后的后台点击（`ax-invoke`，`roi_changed=true`）。

> **M1 实测环境说明**：本机自动化为已锁定的 RDP 会话（`GetForegroundWindow()==0`）。UIA 写/调用动作每次约 2 秒（系统行为，六时钟如实记录）；`SendInput`/`SetCursorPos` 被系统以 `ERROR_ACCESS_DENIED(5)` 拒绝，因此 `drive` 模式的真实键鼠注入与双击 `Esc` 实按只能在解锁的交互式桌面验证（代码路径、钩子安装与 FakeBackend 单测均已就绪，`autogui doctor` 显示 `input_hooks: installed`）。

---

## M2：Tauri v2 轻伴侣壳 + 预览审批窗 + Overlay 叠层 + 本地快路径（已完成，2026-12-17）

**里程碑目标**：为外部 Agent 装上“看得见、拦得住”的桌面可视化控制面，并补齐高确定性本地操控能力。

### 关键任务
- [x] **Tauri v2 托盘与状态条（`apps/desktop` / `autogui-companion`）**：系统托盘菜单（Show Companion / Show Numbers / Stop / Quit）、实时状态面板（已连接 MCP Agent、模式、绑定窗口、隐私范围提示、最近活动流、一键急停按钮）；主线程保持 COM STA，后台 UIA/WinRT 调度至专用 MTA 线程。
- [x] **独立审批预览浮窗（`approval.html` / `approval.js`）**：收到 `confirm.request` 时独立置顶弹出，渲染目标点击区域 JPEG 局部裁切预览图（密码框区域已涂黑）；Rust 侧强制校验窗口标签（拒绝主渲染进程自审批）与聚焦态，严格执行 **“超时或失焦即取消（`approval_timeout` / `approval_canceled`）”**。
- [x] **透明点击穿透 Overlay（`overlay.html` / `overlay.js`）**：按需拉起与自动销毁；支持 `gui_annotate`（`box`/`circle`/`arrow`/`step`/`label`/`card`/`erase`/`clear`，仅允许十六进制色值防注入）与 `numbered_show`（至多 48 个非重叠交互控件编号徽章，默认 20 秒过期）。
- [x] **参数化本地工作流（`gui_workflow`）**：支持 `save` / `list` / `run` / `delete`（持久化至 `workflows.json`），内置 `dsl` / `wait_for` / `expect` / `sleep_ms`；参数模板 `{{name}}` 仅允许出现在引号内并自动转义，阻断引号/分号命令注入。
- [x] **混合定位（`gui_point`）**：实现 `AX 树 -> 本地离线 WinRT OCR (Windows.Media.Ocr) -> 本地环回 Ollama VLM (qwen3-vl:2b-instruct)` 三级定位管线，仅返回候选坐标与置信度，绝不执行点击。

### 验收标准（DoD）
1. [x] `confirm.request` 超时或失焦 100% 返回 `approval_timeout` / `approval_canceled`，主窗口自审批被 Rust 侧拒绝；聚焦态显式点击 `Allow once` 正常执行后台 `ax-invoke` 并更新目标状态（`scripts/e2e_companion.mjs` 30/30 项实测通过）。
2. [x] `gui_act` 点击无效按钮（`No effect`）触发 `roi_unchanged_abort` 并阻断后续依赖步骤；全部 9 个 MCP 工具（含 `gui_point` AX+OCR、`gui_annotate`、`gui_workflow` 参数转义与断言超时）经 `scripts/e2e_mcp.mjs` 全链路通过。
3. [x] 发布版体积与内存实测（`cargo build --release --workspace --locked`，debug/release `clippy -D warnings` 均零警告，79 项工作区离线单测全通过）：
   - `autogui.exe`：**1.39 MB**；`autogui-companion.exe`：**9.44 MB**（远小于 40 MB 目标）。
   - `autogui-companion.exe` Rust 主进程空载内存：**30.32 MB Working Set / 5.77 MB Private**（< 100 MB）；注：主状态窗打开时系统共享 WebView2 子进程树合计约 289.7 MB Working Set，后续可在最小化到托盘时销毁主 WebView 仅留 Rust 守护 + 原生托盘以进一步降低常驻内存。

> **M2 说明**：本机未安装 `cargo-tauri` / `makensis` / `ollama`，因此 NSIS 安装包打包留待 M4 签名发布流水线，Ollama VLM 定位路径已通过本地模拟服务完成单测与环回安全校验（非环回地址硬拒绝），真机实测 `gui_point` 已覆盖 AX 与离线 Windows OCR 两级。

---

## M3：内置流式大脑 + 实时多模态 + 可选本地语音（进行中：Part 1 已完成，2026-12-17）

**里程碑目标**：不仅能被 Codex 驱动，自身也可作为独立轻量多模型桌面 Agent 运行（支持纯本地离线）。

### 关键任务
- [x] **无 SDK 薄模型适配器（`crates/autogui-brain`）**：基于 `reqwest`（blocking + OS 原生 `native-tls`/Schannel，禁用 HTTP 重定向，错误自动脱敏 API Key），支持 `openai:`、`anthropic:`、`gemini:`（Key 仅走 `x-goog-api-key` 请求头，不入 URL）、`openrouter:`、`deepseek:`（默认关闭 `thinking` 降延迟）、`ollama:`（`/api/chat` NDJSON 流式 + 仅环回地址校验）、`lmstudio:`、`openai-compatible:` 与零网络离线 `fake:demo`。
- [x] **流式逐行执行 + 独立 Decider + `autogui run` CLI**：`BrainRunner` 通过增量 `SseReader`/`NdjsonReader` + `LineAssembler` 在模型吐出完整 DSL 行的瞬间立即过安全门执行（记录 `ttfa_ms`），遇到 `no_approval_ui` / `approval_canceled` / `roi_unchanged_abort` / `kill_switch` 立即 `ControlFlow::Break` 中断 HTTP 流；`LocalDecider` + `StructuredDecider` 负责完成判定/计划过期/风险复核（本地启发式风险底线不可被远程模型削弱，畸形 JSON 失败关闭）；已通过 16 项离线与本地模拟 HTTP SSE/NDJSON 测试及 16 项真窗口 `scripts/e2e_brain.mjs` 实测。
- [ ] **实时与订阅复用**：支持 Gemini Live / OpenAI Realtime 与持久化沙箱 Codex CLI 桥接。
- [ ] **可选本地语音（Feature Flag）**：20ms 静默抢跑 VAD（6/13 块提前启动）+ 内置 ONNX ASR（Parakeet / Whisper）+ 中英多语言本地指令直达（< 300ms 本地滚动/切标签/编号点击）。
- [x] **六时钟回放与压测 + Codex 底座实用化升级（2026-12-17 ~ 2026-12-18）**：
  - 上线 `autogui replay [PATH] [--limit N] [--json]`（读取六时钟 JSONL，输出逐命令耗时表及 P50/P95/Max 汇总）与 `autogui bench [--private APP | --screen] [--runs N]`（离线压测窗口枚举、AX 树、WGC 热抓帧与离线 Windows OCR 延迟）。
  - 打通 **`autogui mcp` (stdio) -> 运行中 `autogui-companion` 自动桥接**（`companion.json` + 256-bit 每进程随机 Bearer Token）：Codex 挂载标准 stdio MCP 即可零配置复用伴侣壳的托盘监控、Overlay 与局部 JPEG 预览审批弹窗（无伴侣壳时自动回退无头模式）。
  - 伴侣壳新增 **`--tray` 极低内存托盘模式**及关窗销毁主 WebView2：托盘空载零 WebView2 进程，实测仅 **16.75 MB** Working Set（点击托盘 "Show Companion" 按需重建主窗）。
  - 上线 **工作区保护（Workspace Guard：`Behind` / `Split` / `Off`）**：默认在 Codex 等工作窗背后还原并排版目标窗，阻止目标窗最大化/全屏抢占焦点；后台动作后自动恢复前台焦点。
  - 上线 **三层可定制安全门与全中文伴侣 UI**：硬底线（密码框 + `Ctrl+Alt+Delete`）> 有序按应用/窗口规则 `AppRule`（含审批弹窗一键「本应用以后放行」安全类别记忆）> 全局默认预设；支持 `简体中文 / English` 实时切换与本地原子持久化 `settings.json`。
  - 扩展 Drive 模式绘图与拖拽 DSL（`drag`、`stroke`、`mousedown`、`mouseup`），每步检查急停与接管。
  - 上线 **本地多模态快手闭环（第 10 个 MCP 工具 `gui_fast_run`）**：支持 **OpenAI 标准格式**、**OpenCode Go 套餐订阅格式**（自动注入 `x-opencode-session` / `x-opencode-client` / `x-opencode-request` / `User-Agent` 路由头）与 **DeepSeek 官方格式**；支持思考模式开关（`off` / `on` / `auto`）、5 档思考强度 `reasoning_effort`（`auto` / `low` / `medium` / `high` / `max`）、可选思考预算、自定义 HTTP 请求头、SSE 自动跳过 `reasoning_content`，以及伴侣「设置 → 快手模型」热配置与一键「测试连通」。
  - 补齐 Windows 绿色分发打包脚本（`scripts/package-release.ps1`）与 Codex 一键接入脚本（`scripts/setup-codex.ps1`），并新增交接文档 [docs/HANDOFF.md](HANDOFF.md)。
  - 已通过 `cargo test --workspace --locked`（**109 项全通过**）、零警告 `clippy` 与 `scripts/e2e_bridge.mjs`（14/14 项全通过）。

### 验收标准（DoD）
1. 本地 Ollama `qwen3-vl:2b-instruct` 定位基准测试命中率 ≥ 6/7，单次定位中位耗时 < 1.5s。
2. 零网络断网环境下，本地工作流、编号点击与 Ollama 视觉定位可完整运行。

---

## M4：跨端补齐（macOS / Linux）与签名发布流水线（预计 2 周）

**里程碑目标**：保持同一套 `autogui-core` 与 MCP 契约，补齐 macOS 与 Linux 原生后端并建立可信发布流水线。

### 关键任务
- [ ] **`autogui-os-macos`**：`ScreenCaptureKit` + `AXUIElement` + 密码输入框帧级黑幕遮罩 + `CGEvent` + Apple 公证 DMG。
- [ ] **`autogui-os-linux`**：X11 Composite/XInput2 + Wayland `ScreenCast`/`RemoteDesktop`/`GlobalShortcuts` Portals + 纯 Rust `zbus` AT-SPI + AppImage。
- [ ] **Windows Smart App Control 发布校验**：NSIS 安装包与便携 ZIP 全量代码签名、SHA-256 校验清单、`verify-windows.ps1` 洁净机验签与启动测试、SHA-512 自动更新。

### 验收标准（DoD）
1. 三端（Windows / macOS / Linux）通过同一套 `protocol/v1/schema.json` 一致性测试与 `FixtureApp` 后台无障碍验收。
2. Windows 11 开启 Smart App Control 环境下，签名安装包无拦截启动并通过 `autogui doctor` 自检。
