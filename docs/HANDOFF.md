# AutoGUI 工程交接文档（给下一位接手开发的 Agent）

> **最后更新**：2026-12-18  
> **仓库地址**：`https://github.com/wsxtongl/auto_gui`  
> **当前定位**：Windows 优先、纯 Rust 核心 + Tauri v2 轻伴侣、面向 **Codex / Claude Code / Cursor** 的安全桌面 GUI Agent 底座（MCP-First，并支持本地多模态快手闭环 `gui_fast_run`）。

---

## 1. 当前交付快照（已完成并验证）

- **Cargo Workspace（9 个成员，全部 `--locked` 构建）**：
  - `crates/autogui-protocol`：线协议类型、13B `>BdI` 媒体帧头、`WorkspaceGuard`、`AppRule` / `ApprovalPolicy`、`FastBrainFormat` / `ThinkingMode` / `ThinkingEffort` / `FastBrainConfig`。
  - `crates/autogui-dsl`：逐行 DSL 解析器（支持 `press` / `click` / `type` / `focus` / `move` / `drag` / `stroke` / `mousedown` / `mouseup` / `scroll` / `wait` / `keydown` / `keyup`）。
  - `crates/autogui-safety`：确定性三层安全门（硬底线 > 按应用/窗口 `AppRule` > 全局默认兜底）、防最大化拦截、`HeldState`、双击 `Esc` 急停、指针接管容差。
  - `crates/autogui-core`：`OsBackend` Trait、`Session` 状态机、`ApprovalHub`（含弹窗安全规则建议）、ROI 差分校验、混合定位（AX → OCR → VLM）、参数化工作流、透明 Overlay、六时钟 JSONL、`FakeBackend`。
  - `crates/autogui-os-windows`：原生 Win32/WinRT/COM 后端（WGC + D3D11 + 密码区帧级涂黑、COM UIA 缓存读取与后台 Pattern 执行、`Windows.Media.Ocr`、窗口工作区排版与焦点恢复、`SendInput` 15ms 节流 + 独立线程 `WH_KEYBOARD_LL`/`WH_MOUSE_LL`、`FixtureApp`）。
  - `crates/autogui-brain`：零 SDK 薄 HTTP/SSE/NDJSON 多模型适配器，支持 `openai` / `opencode-go` / `deepseek` / `anthropic` / `gemini` / `openrouter` / `ollama` / `lmstudio` / `openai-compatible` / `fake`；支持流式逐行执行 `BrainRunner`、`LocalDecider` / `StructuredDecider`、思考开关（`off`/`on`/`auto`）、5 档思考强度（`auto`/`low`/`medium`/`high`/`max`）、自定义请求头与连通探针 `probe_fast_brain`。
  - `crates/autogui-mcp`：10 个 MCP 工具（`gui_list_windows`、`gui_bind_session`、`gui_observe`、`gui_ax_query`、`gui_act`、`gui_point`、`gui_annotate`、`gui_workflow`、`gui_fast_run`、`gui_stop`），支持 `stdio`、`DynamicStdioBridge`（自动发现并透明桥接运行中的伴侣壳）与环回 `HTTP + Bearer Token`。
  - `crates/autogui-cli`：`autogui mcp | run | replay | bench | doctor | list-windows | fixture-app | pending | approve`。
  - `apps/desktop`（`autogui-companion`）：Tauri v2 托盘伴侣壳（默认简体中文 + 实时中英切换、`--tray` 空载仅 ~16.75 MB、局部 JPEG 预览审批弹窗 + 一键「本应用以后放行」、透明点击穿透 Overlay、4-Tab 设置页：`应用规则` / `全局默认` / `快手模型` / `通用`）。

- **最近一次验证结果（2026-12-18）**：
  - `cargo test --workspace --locked -q`：**109 / 109 通过**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`：**0 警告**
  - `cargo build --release --locked`：通过（`target/release/autogui.exe`、`target/release/autogui-companion.exe`）
  - 绿色发布打包脚本：[scripts/package-release.ps1](scripts/package-release.ps1) + Codex 一键接入脚本：[scripts/setup-codex.ps1](scripts/setup-codex.ps1)

---

## 2. 近期核心能力实现索引（方便快速定位代码）

| 能力模块 | 核心文件 | 关键设计要点 |
| :--- | :--- | :--- |
| **工作区保护（背后 / 分屏 / 关闭）** | `crates/autogui-protocol/src/lib.rs`<br>`crates/autogui-os-windows/src/winlist.rs`<br>`crates/autogui-safety/src/lib.rs`<br>`crates/autogui-core/src/session.rs` | 记住用户当前工作窗 `user_anchor_hwnd`（如 Codex Desktop）；`Behind` 将目标窗取消最大化并压到锚点窗后；`Split` 左锚点右目标；拦截 `Maximize`/`最大化`/`Win+Up`/`F11`；仅在 `Background` 动作后自动恢复焦点（`Drive` 批次间不抢焦点以免打字串到 Codex）。 |
| **三层可定制安全门 + 弹窗记规则** | `crates/autogui-protocol/src/lib.rs`<br>`crates/autogui-safety/src/lib.rs`<br>`crates/autogui-core/src/approval.rs`<br>`crates/autogui-core/src/session.rs`<br>`apps/desktop/src-tauri/src/main.rs` | 优先级：硬底线（密码框 + `Ctrl+Alt+Delete`）> 有序 `AppRule`（进程名 + 可选窗口标题子串 + 匹配器 + 放行/确认/禁止 + 可选单应用工作区模式）> 全局默认开关。弹窗仅对安全类（`NumberedClick` / `SendMessage`）提供「本应用以后放行」，绝不对 `Payment`/`Delete`/`Credential`/`Shortcut` 提供。 |
| **全中文伴侣 UI + 4-Tab 设置** | `apps/desktop/ui/index.html`<br>`apps/desktop/ui/index.js`<br>`apps/desktop/ui/approval.html`<br>`apps/desktop/ui/approval.js`<br>`apps/desktop/ui/style.css`<br>`apps/desktop/src-tauri/src/main.rs` | 默认 `language: "zh"`（可通过 `AUTOGUI_LANG=en` 覆盖供 E2E 测试使用）；设置原子持久化至 `%LOCALAPPDATA%\AutoGUI\settings.json`（可通过 `AUTOGUI_SETTINGS_FILE` 隔离）；托盘菜单支持切换语言/防遮挡/接管时实时 `refresh_tray_labels()`。 |
| **Drive 绘图与拖拽扩展** | `crates/autogui-dsl/src/lib.rs`<br>`crates/autogui-os-windows/src/input.rs`<br>`crates/autogui-core/src/session.rs` | 支持 `drag`、`stroke`（2–64 点自由轨迹）、`mousedown`、`mouseup`；每步检查急停与用户接管，异常统一释放 `Held` 键鼠状态。 |
| **本地多模态快手闭环（`gui_fast_run`）** | `crates/autogui-protocol/src/lib.rs`<br>`crates/autogui-brain/src/{spec.rs,provider.rs}`<br>`crates/autogui-mcp/src/server.rs`<br>`protocol/v1/mcp-tools.json`<br>`apps/desktop/src-tauri/src/main.rs`<br>`apps/desktop/ui/{index.html,index.js}` | 支持 **OpenAI 标准格式**、**OpenCode Go 套餐订阅**（`https://opencode.ai/zen/go/v1`，自动附加 `x-opencode-session`、`x-opencode-client: cli`、`x-opencode-request`、`User-Agent: opencode/1.0`，支持 `OPENCODE_API_KEY` / `OPENCODE_ZEN_API_KEY`）、**DeepSeek 官方格式**；支持思考模式 `off` / `on` / `auto`、5 档思考强度 `reasoning_effort`（`auto`/`low`/`medium`/`high`/`max`）、可选 `budget_tokens`、自定义 HTTP 请求头与伴侣内「测试连通」；SSE 流只消费 `delta.content`，忽略 `delta.reasoning_content`；开启思考或显式指定 `reasoning_effort` 时自动省略 `temperature`。 |

---

## 3. 不可破坏的安全与兼容性不变量（必读）

1. **权限边界（仅本地人类可改）**：
   - `drive_consent`、`workspace_guard`、`approval_policy`、`fast_brain`（`settings.json`）**严禁暴露写接口给 MCP / LLM 客户端**；
   - Tauri 命令 `companion_set_drive_consent`、`companion_set_workspace_guard`、`companion_get_settings`、`companion_save_settings`、`companion_reset_settings`、`companion_test_fast_brain` 必须校验 `window.label() == "main"`；
   - `approval_decide` 必须校验 `window.label() == "approval"` 且仅在弹窗持有焦点时允许 `allow_once`；超时/失焦一律取消（No Timeout Consent）。
2. **密钥零泄露**：
   - `fast_brain.api_key` 仅保存在本地 `settings.json`，**绝不回传给任何 MCP 工具响应、绝不写入伴侣日志或六时钟 JSONL**，上游错误一律过 `scrub_secrets()`；HTTP 客户端禁用重定向（`Policy::none()`）。
3. **硬安全底线**：
   - 密码框（`IsPassword == true`）永不读取值、截图帧级涂黑、写入硬拒绝；`Ctrl+Alt+Delete` 永远硬拒绝；`WindowsTerminal.exe` 禁止私有绑定。
4. **协议与 Schema 严格兼容**：
   - `protocol/v1/schema.json` 中 `SessionState` 与 `ConfirmRequest` 均为 `additionalProperties: false`，修改线协议枚举需同步 `crates/autogui-protocol` 一致性单测；
   - `protocol/v1/mcp-tools.json`、`crates/autogui-mcp/src/server.rs`（`IMPLEMENTED_TOOLS`）、`crates/autogui-mcp/tests/server_tests.rs` 与 `scripts/e2e_mcp.mjs` 的工具列表必须保持一致（当前为 10 个工具）。
5. **Drive 授权不落盘**：
   - `drive_consent` 刻意不保存到 `settings.json`，每次伴侣启动默认关闭，必须由用户主动点击开启（除非未来产品明确引入带提示的按应用 Drive 授权开关）。

---

## 4. Windows 开发、测试与发布注意事项

- **Cargo 环境**：Windows 下确保 `$env:USERPROFILE\.cargo\bin` 在 `PATH` 中，所有命令使用 `--locked`（修改 workspace 内部依赖后用 `cargo generate-lockfile --offline` 刷新 `Cargo.lock`）。
- **防止链接文件锁（`os error 5`）**：执行 `cargo build --release` 前先停掉正在运行的 `autogui-companion.exe` 和 `autogui.exe`：
  ```powershell
  Get-Process autogui-companion,autogui -ErrorAction SilentlyContinue | Stop-Process -Force
  ```
- **微信进程名注意点**：用户本机新版微信 4.0 的可执行文件名为 **`Weixin.exe`**（旧版微信 3.x 为 `WeChat.exe`），其 Qt 自绘输入框不支持纯 UIA `ValuePattern`，需要开启 Drive 模式。
- **质量门槛**：每次提交前确保以下两条全绿：
  ```powershell
  cargo test --workspace --locked -q
  cargo clippy --workspace --all-targets --locked -- -D warnings
  ```
- **真实 Windows E2E**：
  - `scripts/e2e_mcp.mjs`、`scripts/e2e_companion.mjs`、`scripts/e2e_bridge.mjs`、`scripts/e2e_brain.mjs`、`scripts/e2e_codex.mjs`（Node ≥ 22，无第三方依赖）。
  - 注意 `e2e_companion.mjs` 需使用带 `AUTOGUI_DEBUG_PORT` 的 debug 构建，并已通过 `AUTOGUI_SETTINGS_FILE` 与 `AUTOGUI_LANG=en` 隔离宿主配置。
- **打包发行**：
  ```powershell
  powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-release.ps1 -Version 0.2.1
  ```

---

## 5. 推荐的下一步开发方向（供下一位 Agent 参考）

1. **快手模型真实实战调优（高优先）**：
   - 在真实 `DeepSeek-V4.1-Flash`（OpenAI 标准 & OpenCode Go 套餐）下实测 `gui_fast_run` 的首行延迟、思考强度（`off` vs `low` vs `medium`）效果、微信 4.0 / 浏览器 / 画图 3D 的多轮稳定性；
   - 如有需要，在 `BrainRunner` 中加入多轮历史上下文压缩、图片分辨率/JPEG 质量可调选项、以及在伴侣「最近活动」中实时展示 `gui_fast_run` 正在执行的模型与步骤进度；
   - 考虑增加 `gui_fast_run` 的**伴侣面板即时急停打断**：目前 `BrainRunner` 持锁跑循环，可评估在 HTTP 等待期间允许紧急停止信号（如共享 `Arc<AtomicBool>` stop flag）在每个 SSE chunk / turn 边界立刻中断流。
2. **体验打磨（用户高频痛点）**：
   - 伴侣 UI 增加 **「一键接入 Codex / Claude Code / Cursor」** 引导页（复刻 `scripts/setup-codex.ps1` 逻辑到 Rust 命令，零命令行配置）；
   - 应用规则 `AppRule` 评估是否增加可选的 **单应用 Drive 预设**（例如仅允许 `Weixin.exe` / `PaintStudio.View.exe` 快速进入 Drive，降低每次重启手动开关的摩擦，同时保留明确的人类确认/急停红线）；
   - 更新模板按钮中的微信默认程序名（支持同时匹配 `Weixin.exe` 与 `WeChat.exe`，或提供下拉/多进程名逗号分隔匹配）。
3. **中长期路线（见 [docs/ROADMAP.md](ROADMAP.md)）**：
   - M3 剩余：可选 `Jev`（TypeSafe AI System 1 `Choice/Score/Noul`）纯文本极速路由模式、Gemini Live / OpenAI Realtime、可选本地 ONNX ASR 抢跑语音；
   - M4 跨端与签名分发：`autogui-os-macos`、`autogui-os-linux`、NSIS/DMG/AppImage 签名 CI 流水线。
