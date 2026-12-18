# AutoGUI 融合架构设计方案（方案 A · Windows 优先 · Codex/MCP GUI Agent 底座）

> 本文档结合 **[Freefall](https://github.com/walidboulanouar/freefall)** 的工程化底层（协议解耦、Rust 原生无障碍后台执行、多层安全门、流式执行、MCP 生态、六时钟观测）与 **[Opensky](https://github.com/saadkamal/opensky)** 的跨端体验与高可靠护栏（非倒计时预览审批、点击后 ROI 像素差分校验、编号导航、参数化本地工作流、抢跑式本地语音、三端代码签名分发），定型为面向 **Codex / Claude Code / Cursor** 等外部 Coding Agent 的跨端 GUI 执行底座。

---

## 1. 产品定位与核心原则

### 1.1 一等公民定位
- **核心角色**：本地桌面 GUI 执行与观测引擎（**MCP-First**），让 Codex 等外部 Agent 能安全、精准、尽量**不抢用户鼠标**地看屏幕、读无障碍树、操作桌面应用、校验界面反馈。
- **桌面 UI 角色（Tauri v2 轻伴侣）**：不抢占屏幕的轻量化监控/审批/叠层壳——负责系统托盘、实时展示外部 Agent 操作流、渲染**带目标局部截图的审批窗**、透明点击穿透叠层（编号徽章、Guide 标注、执行伴侣光环）以及一键急停。
- **平台优先级**：**Windows 10/11 (x64) 为首要生产级平台**，底层抽象统一 `OsBackend` Trait，保证所有核心状态机、安全门、协议与编排逻辑在任意 OS 上通过 `FakeBackend` 离线测试，后续平滑接入 macOS 与 Linux。

### 1.2 五条不可突破的工程红线
1. **默认安全（Dry-Run by Default）**：任何未显式授权的会话默认处于 `dry-run` 模式（只规划与预览落点，不向 OS 注入输入）；进入 `drive` 模式必须在本地 UI 中显式开启授权开关。
2. **绝不自动同意（No Timeout Consent）**：高危操作（发消息/邮件、删除、支付、凭证输入、高危快捷键、编号点击）必须由人类在独立审批窗中点击 `Allow once`；**倒计时到期或窗口失焦一律自动取消**，绝不自动执行。
3. **Fail-Closed 隐私隔离**：`private` 模式下绑定单一进程实例（`PID + Process Creation Time`）；进程退出、PID 复用、无可见窗口或无法验证密码框边界时立即阻断发帧，绝不降级为全屏捕获。密码/安全字段值永不读取、永不入日志。
4. **用户绝对优先（Human Wins）**：任意模式双击 `Esc`（1 秒内）立即急停并释放全部按住的键鼠状态（`Held`）；`drive` 模式下用户真实键鼠介入立即暂停当前批次并归还控制权。
5. **零 Python 运行时分发**：核心引擎、安全门、MCP Server、L0 快路径与默认大脑全部采用 **Rust** 编译为单一原生可执行文件，根治 Windows Smart App Control 对嵌入式 Python 未签名 `.pyd` 轮子的拦截痛点。

---

## 2. 总体架构与进程拓扑

```mermaid
flowchart TB
    subgraph Agents["外部 AI Agent 客户端"]
        Codex["Codex CLI / Desktop"]
        Claude["Claude Code / Cursor / 其他 MCP 客户端"]
    end

    subgraph Daemon["autogui-daemon (单一 Rust 原生核心进程)"]
        MCP["MCP Gateway (stdio / 127.0.0.1 Bearer HTTP)"]
        WS["Local Protocol Bus (ws://127.0.0.1:8765/v1/session)"]
        Session["Session & Mode State Machine (dry-run / background / drive / guide)"]
        L0["L0 零模型本地引擎 (编号导航 / 参数化工作流 / 本地指令 / 可选抢跑 ONNX ASR)"]
        Brain["内置流式大脑 (Planner DSL / Decider / Pointer Lane / 六时钟 JSONL)"]
        Gate["Safety Gate (确定性拒绝规则 / 风险分级 / ROI 像素差分校验 / 审批协调)"]
        OS["OsBackend Trait + 平台实现 (Windows 优先 / macOS / Linux / Fake)"]
    end

    subgraph Shell["autogui-shell (Tauri v2 轻伴侣桌面壳)"]
        Tray["托盘 & 实时任务监控条"]
        Approve["独立审批浮窗 (目标局部截图预览 + Allow Once / Cancel)"]
        Overlay["透明点击穿透 Overlay (编号徽章 / Guide 标注 / 落点高亮)"]
    end

    Codex <-->|MCP stdio / HTTP| MCP
    Claude <-->|MCP stdio / HTTP| MCP
    MCP <--> Session
    Shell <-->|JSON Envelope + 二进制帧| WS
    WS <--> Session
    Session --> L0
    Session --> Brain
    L0 --> Gate
    Brain --> Gate
    Gate <-->|confirm.request / confirm.reply| WS
    Gate --> OS
    OS -->|变化帧 / AX 元素表 #N / ROI 截图 / 急停信号| Session
```

### 两种运行形态（共享同一套核心引擎）
1. **无头 MCP 模式（`autogui mcp`）**：由 Codex CLI 通过 `stdio` 直接拉起，或连接已在后台运行的 `autogui-daemon`。若伴侣 UI 未启动，任何需要人工确认的高危动作按 **Fail-Closed 策略自动拒绝**（并返回明确错误码提示用户开启伴侣 UI 或切换模式）。
2. **桌面伴侣模式（Tauri v2 托盘常驻）**：开机/手动启动后在后台拉起或内嵌 `autogui-daemon`（监听 `127.0.0.1:8765` WS 与可选 `127.0.0.1:8766` Bearer Token MCP HTTP）。Codex 发起的任何桌面动作均在托盘可见、在 Overlay 高亮落点、高危动作弹窗审批。

---

## 3. Rust Workspace 目录与模块划分

采用 Cargo Workspace 组织，将**平台无关逻辑**与**OS 原生绑定**彻底解耦，确保 90%+ 逻辑在无图形界面 CI 上也能 100% 离线测试：

```text
auto_gui/
├── Cargo.toml                        # Workspace 根配置，所有依赖锁定精确版本 (=x.y.z)
├── protocol/
│   └── v1/
│       ├── schema.json               # Client-Daemon 通信协议 JSON Schema (2020-12)
│       └── mcp-tools.json            # 面向 Codex 等 Agent 的 MCP 工具定义契约
├── crates/
│   ├── autogui-protocol/             # Wire Envelope、二进制帧头 (>BdI 13B)、强类型消息
│   ├── autogui-dsl/                  # 逐行命令语法解析器 (click/type/press #N/point/draw)、按键规范化
│   ├── autogui-safety/               # 确定性安全门、高危快捷键/Shell 拒绝表、Held 键状态机、指针容差
│   ├── autogui-core/                 # OsBackend Trait、Session 状态机、ROI 像素差分校验、Workflows、FakeBackend、六时钟 JSONL
│   ├── autogui-os-windows/           # 【M1 优先】WGC + D3D11 + COM UIA + SendInput(15ms) + LL Hooks + Win32 FixtureApp
│   ├── autogui-os-macos/             # 【M3/M4】ScreenCaptureKit + AXUIElement + 密码框黑幕 + CGEvent
│   ├── autogui-os-linux/             # 【M4】X11 Composite/XInput2 + Wayland Portals + zbus AT-SPI
│   ├── autogui-brain/                # 无 SDK 薄 HTTP/WS 模型适配器、流式逐行 Planner、Decider、Pointer Lane (Qwen3-VL/Dexter)
│   ├── autogui-mcp/                  # MCP Server (rmcp / JSON-RPC over stdio & loopback HTTP + Bearer Token)
│   └── autogui-cli/                  # 统一入口二进制: `autogui mcp` / `autogui serve` / `autogui doctor` / `autogui bench`
├── apps/
│   └── desktop/                      # Tauri v2 轻伴侣壳 (托盘、审批浮窗、Overlay 标注、设置与权限向导)
└── docs/
    ├── ARCHITECTURE.md               # 本文档
    └── ROADMAP.md                    # M1-M4 研发里程碑与验收标准
```

---

## 4. Windows 优先底层工程设计（`autogui-os-windows`）

Windows 端不依赖 PowerShell 子进程，也不使用容易误触发的简单坐标模拟，全部直接调用 Win32 / WinRT / COM 原生 API：

| 能力模块 | Windows 原生 API 方案 | 关键避坑与安全约束 |
| --- | --- | --- |
| **进程身份与窗口枚举** | `OpenProcess` + `GetProcessTimes`（生成不可伪造的 `(pid, creation_time)` 进程句柄）；`EnumWindows` + `IsWindowVisible` + `IsIconic` + `DWMWA_CLOAKED` + `DWMWA_EXTENDED_FRAME_BOUNDS` | 过滤 UWP 幽灵隐藏窗（Cloaked）；`private` 模式禁止绑定 `WindowsTerminal.exe`（防多标签跨上下文泄露）；启动前提示无法控制管理员提权窗口（UIPI 限制）。 |
| **屏幕采集（全屏 & Private）** | `Windows.Graphics.Capture` (WGC) + `ID3D11Device` Staging Texture 回读 + 纯 Rust `jpeg-encoder` | 全屏采集主显示器/指定显示器并等比缩放至最大宽 `1920px`；Private 模式按目标进程顶层窗口逐一捕获并合成到纯黑画布；任一窗口捕获失败或无窗口时 **Fail-Closed 停止出帧**。全程开启 Per-Monitor DPI Aware v2，坐标统一物理像素。 |
| **无障碍树读取（AX）** | 原生 COM `IUIAutomation` + `ElementFromHandleBuildCache`（单次 CacheRequest 拉取 Control View 子树） | 缓存字段严格包含 `IsPassword`，**绝不在缓存请求中拉取 Value**；仅对确认 `IsPassword == false` 且不在密码容器子树内的元素按需读取文本。分配会话级短期索引 `#1..#N`，支持按控件边界自动去重生成编号徽章。 |
| **后台无障碍执行（Background）** | 优先调用 `InvokePattern`、`TogglePattern`、`SelectionItemPattern`、`ExpandCollapsePattern`、`ValuePattern.SetValue`、`SetFocus`；必要时向目标窗口发送定向消息（校验 `WindowFromPoint` 归属目标进程） | **完全不移动真实鼠标指针，不抢占用户前台窗口**；执行前二次复检元素边界与 `IsEnabled`，若元素位移超阈值或窗口变更，拒绝执行并返回 `stale_target`。带修饰键组合快捷键强制要求 `drive` 模式。 |
| **真实键鼠驱动（Drive）** | `SendInput` + `VkKeyScanExW`（适配当前前台键盘布局） | 1. 每条输入记录在 `dwExtraInfo` 打入专属 `EVENT_TAG`，供低级钩子区分机器与人手；<br>2. **打字 15ms 逐字符节流**（规避 Win11 Notepad 突发输入丢字/重字缺陷），单次 `type` 超过 1000 字符拒绝并要求分片；<br>3. 每输入一个字符前检查用户按键/鼠标移动/窗口切换/修饰键按住，异常立刻中止并释放全部 `Held` 键。 |
| **急停与用户接管监控** | 独立线程运行 `WH_KEYBOARD_LL` + `WH_MOUSE_LL`（只监听绝不吞掉系统事件） | 1 秒内两次真实 `Esc` 立即触发全局急停；若钩子消息循环（`GetMessageW`）异常退出，立刻按急停处理并禁止后续输入。支持三档指针容差（`Sensitive 5px` / `Standard 10px` / `Controller 16px`）。 |
| **ROI 点击后像素校验** | 在点击前与点击后（如 +150ms、+450ms 二次采样）截取目标坐标周围 `96x96` 像素块计算感知/像素差分 | 若目标区域在两次采样内均无显著变化，返回 `roi_unchanged: true`，自动熔断当前批量的后续依赖动作（如点击输入框后未激活则阻止后续盲打），并把最新整帧返还给 Codex 重新决策。 |

---

## 5. 面向 Codex 等外部 Agent 的 MCP 接口设计

Codex 这类编程 Agent 的强项是推理、规划与工具编排，短板是**缺乏安全、结构化、低 Token 消耗的桌面感知与后台执行能力**。因此 MCP 工具层不暴露粗糙的“裸鼠标点击”，而是提供**分层、带护栏、可验证**的桌面原语：

| MCP Tool | 职责与核心设计亮点 | Token & 延迟优化 |
| --- | --- | --- |
| `gui_list_windows` | 列出当前可见窗口（进程名、PID、标题、分辨率、是否可后台绑定），便于 Codex 选择 `private` 绑定目标。 | 纯 JSON，0 图片开销。 |
| `gui_bind_session` | 绑定目标应用（`private`）或全屏（`screen`），设置运行模式（`dry-run`/`background`/`drive`/`guide`）。 | 绑定后锁定 `(pid, creation_time)`，防操作串窗。 |
| `gui_observe` | 获取当前帧（支持变化门控与质量/缩放参数）+ 当前模式/绑定窗口状态 + 可选 **AX 元素清单 `#1..#N`**（默认屏蔽密码框）。 | 若画面未变返回 `unchanged: true` 省去重复发图；优先靠 AX 结构化文本定位。 |
| `gui_ax_query` | 按名称/角色（如 `role=Button, name~="Save"`）在目标应用无障碍树中精确检索元素，返回 `#N` 与坐标。 | 无需截图即可完成精准控件查找。 |
| `gui_act` | 执行单条或多条标准 DSL 指令（如 `press #12`、`type #4 "hello"`、`scroll 500 400 0 -300`），**全部经过本地安全门**，支持 `verify_roi: true` 点击后效果校验。 | 支持后台无障碍执行，失败自动熔断后续步并返回原因与最新状态。 |
| `gui_point` | 当控件未暴露给 AX 树（如 Canvas/自绘界面）时，按自然语言描述（`"Apply button"`）调用本地 OCR 兜底或可选小 VLM（如 Ollama `qwen3-vl:2b`）返回候选坐标，**不直接点击**。 | 解决 Codex 视觉坐标漂移问题，定位与执行解耦。 |
| `gui_annotate` | 在透明 Overlay 上画框、箭头、步骤编号或文字卡片（Guide 模式与调试可视化），绝不触发任何键鼠事件。 | 适合让 Codex 教用户操作或标出排查重点。 |
| `gui_workflow` | 列出或运行用户预先保存的本地参数化工作流（如 `run workflow export-report {"month":"2026-12"}`），带 `wait for`/`expect` 断言。 | 确定性高频步骤 0 Token 零误差执行。 |
| `gui_stop` | 立即终止当前正在执行的动作批次、清空待审批队列并释放所有按住的按键。 | 任何异常下的确定性退出通道。 |

### Codex CLI 接入示例（`~/.codex/config.toml`）
```toml
[mcp_servers.autogui]
command = "autogui"
args = ["mcp", "--mode", "background"]
```
> 当桌面伴侣（Tauri v2）运行时，`autogui mcp` 自动复用其本地守护会话，Codex 的每一步都会实时显示在托盘与 Overlay 上，遇到高危操作时弹窗由你点击 `Allow once`。

---

## 6. 多层安全门（Safety Gate）流水线

每一条命令（无论是来自 Codex MCP、内置流式 Planner 还是本地快捷工作流）在抵达 `OsBackend` 之前必须串行通过 5 道本地关卡：

1. **语法与边界校验（`autogui-dsl`）**：拒绝非法坐标、超长 `type`（>1000 字符）、畸形快捷键、控制字符注入；禁止任何拼接调用系统 Shell。
2. **模式与范围硬门禁（Mode & Scope Guard）**：
   - `guide` 模式：客户端层硬拒绝一切非绘制指令。
   - `dry-run` 模式：只产出计划与 Overlay 预览，不注入系统输入。
   - `private` 模式：校验目标窗口归属 `(pid, creation_time)`，禁止越界坐标与后台跨窗输入。
3. **确定性风险分级（Rule-Based Gate）**：
   - **硬拒绝（Deny）**：操作密码字段、修改系统安全策略、命中高危终端命令模式（如 `rm -rf`、`format`、`curl | sh` 等）。
   - **必须人工确认（Confirm）**：发送消息/邮件、删除操作（含 `Shift+Delete`）、支付/下单、凭证提交、`drive` 模式下的高危快捷键、编号点击。
   - **静默放行（Allow）**：滚动、窗口观测、Guide 标注、非破坏性后台聚焦/查询。
4. **独立审批预览（No Timeout Consent）**：通过协议发送 `confirm.request`（携带动作摘要、目标应用、点击点周边裁切预览图）至 Tauri 独立审批窗；用户点击 `Allow once` 授权单次执行，**超时/失焦/按 Esc 一律取消**。
5. **执行中防漂移 + 执行后 ROI 校验**：执行前二次复核 AX 元素与前台焦点；点击类动作执行后检查局部像素差分，未生效则立即中止后续步骤并返回观测报告。

---

## 7. 跨端协议与可观测性

### 7.1 统一线协议（`protocol/v1/schema.json`）
- **控制面**：JSON Text Frame（Envelope 包含 `type`、`id`、`session`、`ts`、`data`），所有消息体通过 JSON Schema 2020-12 强校验。
- **数据面**：Binary Frame，13 字节大端头 `>BdI`（`kind: u8` + `ts: f64` + `seq: u32`），支持 `1=screen_frame (JPEG)`、`2=audio_in (PCM16 24kHz)`、`3=voice_out (PCM16 24kHz)`、`4=roi_preview (PNG/JPEG)`。
- **演进优势**：即使未来你想外挂一个 Python 实验性 Brain（如接入自定义 PyTorch/MLX 视觉模型），只需实现该 WebSocket 协议即可直接驱动全套 Rust OS 引擎与 Tauri 审批界面。

### 7.2 六时钟 JSONL 性能剖析（Six Clocks）
每次动作在本地 `runs/<date>.jsonl` 记录 6 个精确时间戳，便于定位瓶颈：
1. `t_observe`（画面/AX 树采集耗时）
2. `t_transport`（MCP / WS 传输与序列化耗时）
3. `t_infer`（外部 Agent 或内置 Planner/Pointer 推理耗时）
4. `t_gate`（安全门评估 + 人工审批等待耗时，审批耗时单独拆分统计）
5. `t_dispatch`（OS 底层注入/UIA 调用耗时）
6. `t_feedback`（ROI 像素差分校验与结果回传耗时）

---

## 8. 安全分发与代码签名（Windows Smart App Control 就绪）

- **单二进制优势**：相比 Freefall 打包嵌入式 Python（存在大量未签名第三方 `.pyd` 轮子），本方案产出：
  - `autogui.exe`（纯 Rust CLI + Daemon + MCP Server，可单独给 Codex 开发者免安装使用）
  - `AutoGUI-Setup.exe`（Tauri v2 NSIS 安装包，使用系统自带 WebView2，体积极小）
- **供应链治理**：
  - `Cargo.toml` 全部精确锁版本并强制 `--locked` 构建；CI 集成 `cargo-deny`（漏洞、许可证与 crates.io 来源审计）与 `gitleaks`。
  - 发布产物输出 `SHA256SUMS`，Windows 签名覆盖主程序与所有随包 `.dll`，支持在开启 Smart App Control 的 Windows 11 洁净环境自动化验签启动。
