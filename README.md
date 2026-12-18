# AutoGUI

**面向 Codex / Claude Code / Cursor 等 AI Agent 的安全桌面 GUI 执行底座（Windows 优先 · 纯 Rust 内核 · Tauri v2 轻伴侣）。**

融合 **[Freefall](https://github.com/walidboulanouar/freefall)** 的工程化底层（原生无障碍后台执行、本地多层安全门、流式逐行执行、MCP 接入、六时钟可观测性）与 **[Opensky](https://github.com/saadkamal/opensky)** 的高可靠交互护栏（带局部截图的超时即取消审批、点击后 ROI 像素差分校验、编号导航、参数化本地工作流）。

---

## 核心亮点

- **不抢鼠标、不挡打字**：默认走 Windows 原生无障碍（UIA）后台操作，并内置 **工作区保护（背后模式 / 左右分屏 / 关闭）**——你一边在 Codex 打字，AI 一边在背后或右侧操作浏览器/软件，目标窗口不会最大化盖住你，也不会抢走键盘焦点。
- **零依赖开箱即用**：纯 Rust 编译，无需安装 Rust、Python 或 Node.js。下载绿色压缩包双击一键脚本即可接入 Codex，托盘静默运行空载仅 **~16.75 MB** 内存。
- **随时急停，人类永远优先**：支持 **双击 `Esc`**、**晃动鼠标立即接管**、以及伴侣面板/托盘红色 **「紧急停止」** 按钮，任意时刻瞬间打断 AI 并自动释放全部按住的按键/鼠标键。
- **三层可定制安全门（全中文设置界面）**：
  1. **硬底线（不可绕过）**：密码框永远禁止读取/写入且截图帧级涂黑；`Ctrl+Alt+Delete` 永远硬拒绝；终端窗口禁止后台绑定。
  2. **按应用 / 窗口规则**：可按进程名（如 `Weixin.exe`、`msedge.exe`）与窗口标题自定义「放行 / 需确认 / 禁止」及专属工作区保护模式；审批弹窗支持一键 **「本应用以后放行（记住规则）」**（仅限普通点击与发送类，支付/删除/系统快捷键绝不支持一键记忆）。
  3. **全局默认兜底**：内置「日常推荐 / 拦截发消息 / 严格模式」预设与 5 类开关，本地持久化且仅人类可改（AI 无法修改）。
- **既能后台点击，也能真实操控**：需要操作微信、画图 3D 等自绘界面时，可在伴侣面板手动开启 **「允许接管（Drive）」**，支持真实键鼠、拖拽 `drag`、自由轨迹绘制 `stroke` 与精确按键。

---

## 普通用户：3 步快速安装与上手（Windows 10/11）

> 无需任何编程环境，直接从 [Releases 页面](https://github.com/wsxtongl/auto_gui/releases) 下载即可。

### 第 1 步：下载并解压

前往 **[Releases](https://github.com/wsxtongl/auto_gui/releases)** 下载最新版 `AutoGUI-v*-windows-x64.zip`，解压到一个**固定目录**（例如 `C:\AutoGUI\`，不要留在临时解压文件夹里）。

解压后包含：
- `autogui.exe` — MCP 桥接服务与 CLI
- `autogui-companion.exe` — 桌面伴侣（托盘、审批弹窗、工作区保护、中文设置）
- `一键接入Codex.cmd` — 自动写入 Codex 配置并启动伴侣
- `启动伴侣.cmd` — 日常手动启动伴侣

### 第 2 步：接入你的 AI 客户端

#### 接入 Codex（Desktop / CLI，最推荐）
直接双击解压目录里的 **`一键接入Codex.cmd`**，脚本会自动：
1. 备份你原有的 `%USERPROFILE%\.codex\config.toml`；
2. 写入 `[mcp_servers.autogui]` 指向当前目录的 `autogui.exe`；
3. 自动启动 **AutoGUI 伴侣**。

也可以手动在 `%USERPROFILE%\.codex\config.toml` 末尾添加：

```toml
[mcp_servers.autogui]
command = "C:/AutoGUI/autogui.exe"
args = ["mcp"]
```

#### 接入 Cursor / Claude Desktop / Claude Code
在对应客户端的 MCP 配置（如 Cursor `.cursor/mcp.json`、Claude Desktop `claude_desktop_config.json` 或 Claude Code MCP 配置）中加入：

```json
{
  "mcpServers": {
    "autogui": {
      "command": "C:\\AutoGUI\\autogui.exe",
      "args": ["mcp"]
    }
  }
}
```

> **提示**：Claude Code 也可以直接运行命令添加：
> `claude mcp add autogui -- "C:\AutoGUI\autogui.exe" mcp`

### 第 3 步：重启客户端并验证

**重启一次 Codex（或 Cursor / Claude）**，确认右下角托盘有 **AutoGUI 伴侣** 图标在运行，然后在对话框里发送：

```text
用 autogui 列出我现在打开的窗口
```

如果 AI 返回了你当前桌面的窗口列表，就说明已经全部接通！

---

## 日常使用指南

### 1. 常用指令示例（直接对 Codex 说）

- **看窗口 & 后台浏览网页（不抢鼠标）**：
  > “用 autogui 绑定我的浏览器窗口，帮我看一下当前页面内容并点击搜索框输入 Rust MCP”
- **左右分屏协同**：
  > 先在 AutoGUI 伴侣主面板把「工作区保护」点成 **`分屏`**，然后让 Codex 操作浏览器，你的 Codex 留在左半屏、浏览器自动排在右半屏。
- **操作微信 / 画图 3D 等需要模拟键鼠的软件**：
  1. 在 AutoGUI 伴侣主面板点击 **「允许接管：关」** 切换为 **「允许接管：开」**（或右键托盘图标开启）；
  2. 对 Codex 说：“用 autogui 绑定微信，给文件传输助手发一句测试消息” 或 “用 autogui 绑定画图 3D，在画布上画一个笑脸”。
- **用完收权**：
  - 随时在伴侣面板点 **「允许接管：开 → 关」** 切回纯后台安全模式；
  - 任何时候想立刻叫停：**连按两下 `Esc`**、**晃动鼠标**、或点击伴侣红色 **「紧急停止」** 按钮。

### 2. 伴侣面板各功能说明

- **工作区保护（`背后` / `分屏` / `关闭`）**：
  - `背后`（默认）：将目标窗口还原并置于你当前打字窗口的背后，阻止其最大化，后台动作后若抢了焦点会自动还给你。
  - `分屏`：自动把目标窗口平铺到右半屏、你的工作窗口保留在左半屏。
  - `关闭`：不做窗口排版干预。
- **允许接管（Drive 模式）**：
  - 默认永远为 **关闭**（重启后自动归零，AI 无法自行开启），只允许人类在本地伴侣面板或托盘手动开启。
  - 关闭时：AI 只能使用 Windows 无障碍（UIA）后台操作，绝不碰你的鼠标键盘。
  - 开启时：允许 AI 发送真实鼠标点击、拖拽、轨迹绘制与键盘输入；检测到你真实移动鼠标或按键会立即暂停并交还控制权。
- **右上角「设置」**（支持 `简体中文 / English` 实时切换）：
  - **应用规则**：按软件进程名（可点「当前」一键填入已绑定进程）与窗口标题配置 `放行 / 需确认 / 禁止` 以及单应用工作区模式；自上而下优先匹配。
  - **全局默认**：未命中应用规则时的兜底策略（含「日常推荐」「拦截发消息」「严格模式」3 个快捷预设）。
  - **快手模型（`gui_fast_run`）**：支持 **OpenAI 标准格式**、**OpenCode Go 套餐订阅格式**（自动附带 `x-opencode-session` / `x-opencode-client` / `x-opencode-request` / `User-Agent` 路由头）及 **DeepSeek 官方格式**，支持多模态传图、**思考模式开关**（`off` 关闭思考极速 / `on` 开启思考 / `auto` 自动）、**5 档思考强度 `reasoning_effort`**（`auto` / `low` / `medium` / `high` / `max` + 可选思考预算）、任意自定义请求头与一键「测试连通」。开启后，Codex 可直接调用 `gui_fast_run` 将多步桌面子任务交给本地快模型高速闭环跑完。
  - **通用**：切换界面语言、默认工作区保护、审批超时时间、指针接管灵敏度、恢复默认。
- **托盘常驻省内存**：关闭伴侣主窗口不会退出程序，而是释放 WebView2 界面进程并缩回右下角托盘（内存降至 ~16.75 MB）；右键托盘图标可随时打开面板、切换工作区/接管或急停。

### 3. 常见问题（FAQ）

1. **为什么 AI 提示 `drive_consent_required` / 请开启 Allow Drive？**
   - 说明当前软件（例如新版微信 `Weixin.exe`、画图 3D、游戏或某些 Qt/Canvas 界面）不支持纯后台无障碍输入，需要真实的键鼠驱动。打开右下角 **AutoGUI 伴侣**，在主面板点一下 **「允许接管：关」** 变成 **「开」** 后让 AI 继续即可。
2. **微信规则该填 `WeChat.exe` 还是 `Weixin.exe`？**
   - 微信 3.x 旧版进程名是 `WeChat.exe`，**微信 4.0 新版进程名是 `Weixin.exe`**。不确定时，先让 AI 绑定一次窗口，再到伴侣「设置 → 应用规则 → 新增规则」点一下 **「当前」** 按钮，就会自动填上精确的进程名。
3. **右下角系统托盘找不到 AutoGUI 图标？**
   - Windows 11 默认会把新应用的托盘图标折叠进右下角 **`^`（显示隐藏的图标）** 抽屉里，点开 `^` 即可看到，也可以把它拖到任务栏常驻显示。
4. **重启电脑后希望自动后台启动伴侣？**
   - 在 PowerShell 中执行一次 `.\setup-codex.ps1 -AddStartup`，会在 Windows 启动文件夹创建静默托盘启动快捷方式（`autogui-companion.exe --tray`）。
5. **审批弹窗点了外面怎么直接取消了？**
   - 这是刻意的防误触安全设计：**超时或弹窗失焦一律自动取消（Fail-Closed）**，绝不自动同意。

---

## 开发者指南：从源码构建与测试

### 环境要求
- Windows 10/11 (x64)
- Rust 工具链（`stable-x86_64-pc-windows-msvc`）与 MSVC 构建工具（Visual Studio Build Tools）
- （可选，仅 E2E 脚本）Node.js ≥ 22

### 构建与打包

```powershell
# 1. 编译 Release（产出 target\release\autogui.exe 与 autogui-companion.exe）
cargo build --release --locked

# 2. 自检本机环境（钩子、窗口枚举、WGC 抓帧）
.\target\release\autogui.exe doctor --capture-test

# 3. 静默托盘启动伴侣壳（供 Codex stdio MCP 自动发现并桥接）
.\target\release\autogui-companion.exe --tray

# 4. 打包 Windows x64 绿色发行包到 dist\（含 SHA256SUMS.txt）
powershell -ExecutionPolicy Bypass -File .\scripts\package-release.ps1 -Version 0.2.0
```

### 运行测试与质量检查

```powershell
cargo test --workspace --locked                                  # 109 项离线单测 + MCP/Brain/Bridge 契约测试
cargo clippy --workspace --all-targets --locked -- -D warnings   # 零警告检查

# 真实 Windows 端到端测试（Node >= 22，无第三方依赖）
node scripts/e2e_mcp.mjs                                         # 全部 10 个 MCP 工具 + OCR + 工作流 + ROI 熔断
node scripts/e2e_companion.mjs                                   # Tauri v2 伴侣壳 + 审批预览浮窗 + 透明 Overlay
node scripts/e2e_bridge.mjs                                      # Codex stdio 自动桥接伴侣 + --tray + replay/bench
node scripts/e2e_brain.mjs                                       # autogui run 流式逐行规划 + SSE 模拟服务端到端
node scripts/e2e_codex.mjs                                       # 真实 codex-cli 挂载 autogui mcp 端到端
```

### CLI 其他常用命令

```powershell
# 启动内置测试靶子窗口（普通文本框、密码框、Save/Send/Delete/No effect 按钮）
autogui fixture-app --title "AutoGUI Fixture" --sentinel "SENTINEL-PW-42"

# 使用内置流式多模型大脑（支持 openai/anthropic/gemini/openrouter/deepseek/opencode-go/ollama/lmstudio，支持 --thinking / --thinking-effort / --header）
autogui run --provider fake:demo --decider local --mode dry-run --private "AutoGUI Fixture" --text "demo"
autogui run --provider opencode-go:deepseek-v4.1-flash --thinking on --thinking-effort low --mode background --private "AutoGUI Fixture" --text "填表并保存"

# 查看六时钟延迟报表 / 离线测量本机采集、AX 与 OCR 耗时
autogui replay
autogui bench --private "AutoGUI Fixture" --runs 5

# 无伴侣壳（无头模式）下查看与放行待审批动作
autogui pending
autogui approve <confirm_id>
autogui approve <confirm_id> --decision cancel
```

---

## 已实现 MCP 工具（10 个工具）

| 工具 | 说明 |
| :--- | :--- |
| `gui_list_windows` | 列出可见、非 cloaked 的顶层窗口（pid、hwnd、标题、可执行路径、矩形、`can_background`）。`WindowsTerminal.exe` 标记为不可后台绑定。 |
| `gui_bind_session` | 绑定目标（`private` 作用域需 `target_app` 或 `target_pid`；缺省绑定前台窗口）并切换模式；`background` 强制 `private`；`drive` 需本地人工授权。 |
| `gui_observe` | 抓取变化门控帧（可返回 base64 JPEG）与 AX 元素表 `#1..#N`（密码框只给标签/位置，永不读取值）；AX 与图像可分别开关。 |
| `gui_ax_query` | 按 `role` / `name_contains` 过滤 AX 树并开启新 generation，不传截图。 |
| `gui_act` | 执行 1–16 条 DSL 指令；每条经过解析 → 安全门 → 审批（如需）→ 执行 → 点击后 ROI 校验；返回逐条结果与六时钟耗时。 |
| `gui_point` | 按自然语言描述定位候选坐标：`AX 树 -> Windows.Media.Ocr 本地离线 OCR -> 本地环回 Ollama VLM`，绝不执行点击。 |
| `gui_annotate` | 在透明点击穿透 Overlay 绘制 `box`/`circle`/`arrow`/`step`/`label`/`card` 或 `erase`/`clear`，绝不注入系统输入。 |
| `gui_workflow` | 管理参数化本地工作流（`save`/`list`/`run`/`delete`），支持 `wait_for`/`expect`/`sleep_ms` 与安全参数转义，零 LLM 费用。 |
| `gui_fast_run` | 将已绑定窗口上的多步桌面子任务委派给本地多模态快手模型（OpenAI 标准 / OpenCode Go 套餐 / DeepSeek，可开关思考），单次调用完成本地高速闭环并受全部安全门保护。 |
| `gui_stop` | 立即取消待审批、释放全部按住按键并暂停会话；再次 `gui_bind_session` 才恢复。 |

## DSL 指令速查（`gui_act.lines`）

```text
press #12                                         后台调用元素 #12（Invoke/Toggle/Select/Expand，回退 SetFocus）
click #12                                         同 press #12
type #4 "hello"                                   后台通过 ValuePattern 写入元素 #4（密码框硬拒绝）
focus #4                                          后台将焦点移到元素 #4
press enter | press ctrl+shift+s                  按键/快捷键（后台仅允许无修饰键；组合键需 drive）
type "text" | type --replace "text"               向当前焦点打字（仅 drive，15ms/字符节流）
click 640 400 [left|right|middle]                 坐标点击（仅 drive）
move 640 400                                      指针移动（仅 drive）
drag 100 200 400 200 [left|right|middle] [steps]  平滑拖拽，每步检查急停/接管，异常自动松键（仅 drive）
stroke 100 200 180 240 260 210 [left|right|middle] 多段自由轨迹绘制（2–64 点，仅 drive）
mousedown [x y] [left|right|middle] / mouseup     按下/松开鼠标键（记入 Held 状态，仅 drive）
scroll 500 400 0 -300                             滚轮（后台模式通过 PostMessage，限定在目标窗口内）
wait 250                                          等待毫秒
keydown ctrl | keyup ctrl                         按住/松开按键（急停时自动统一释放）
```

## 架构、路线图与工程交接文档

- 给下一位开发 Agent 的交接手册：[docs/HANDOFF.md](docs/HANDOFF.md)
- 完整架构与工程设计：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 分阶段路线图与验收标准（M1–M4）：[docs/ROADMAP.md](docs/ROADMAP.md)
- Client–Daemon 统一通信协议（JSON Schema 2020-12）：[protocol/v1/schema.json](protocol/v1/schema.json)
- 面向 Codex / MCP 的工具集契约：[protocol/v1/mcp-tools.json](protocol/v1/mcp-tools.json)

## 仓库目录结构

```text
apps/
  desktop/              Tauri v2 轻伴侣壳（托盘、工作区保护、3 层中文设置、审批预览浮窗、透明 Overlay）
crates/
  autogui-protocol/     线协议类型、AppRule/ApprovalPolicy、WorkspaceGuard、13B 二进制帧头、schema 对齐测试
  autogui-dsl/          逐行指令解析（含 drag/stroke/mousedown/mouseup）、按键规范化、边界校验
  autogui-safety/       确定性安全门、硬底线 + 应用规则 + 全局兜底、防最大化、HeldState、双击 Esc 检测
  autogui-core/         OsBackend Trait、Session 状态机、审批协调、ROI 差分、混合定位、工作流、Overlay、六时钟、FakeBackend
  autogui-os-windows/   WindowsBackend：winlist / placement / input(LL hooks+SendInput) / uia(COM) / capture(WGC) / ocr(WinRT) / fixture
  autogui-brain/        无 SDK 薄 HTTP/SSE/NDJSON 多模型适配器、流式逐行 Planner、独立 Decider
  autogui-mcp/          MCP JSON-RPC 服务（9 工具）、stdio 自动伴侣桥接、HTTP 传输、环回审批控制台
  autogui-cli/          autogui 统一入口（mcp / run / replay / bench / doctor / list-windows / fixture-app / pending / approve）
protocol/v1/            schema.json、mcp-tools.json
scripts/                setup-codex.ps1、package-release.ps1、e2e_*.mjs
docs/                   ARCHITECTURE.md、ROADMAP.md
```

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
