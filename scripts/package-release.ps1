<#
.SYNOPSIS
    打包 AutoGUI Windows x64 绿色发行版（zip + SHA256SUMS.txt）
#>
param(
    [string]$Version = '0.2.0',
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path (Split-Path -Parent $PSCommandPath) '..')).Path
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if (Test-Path $cargoBin) {
    $env:PATH = "$cargoBin;$env:PATH"
}

if (-not $SkipBuild) {
    Write-Host '[1/3] 编译 Release 二进制...' -ForegroundColor Cyan
    Push-Location $repoRoot
    try {
        cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo build 失败 (exit=$LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
}

$releaseDir = Join-Path $repoRoot 'target\release'
$cliExe = Join-Path $releaseDir 'autogui.exe'
$companionExe = Join-Path $releaseDir 'autogui-companion.exe'
if (-not (Test-Path $cliExe) -or -not (Test-Path $companionExe)) {
    throw "缺少 Release 二进制文件，请先运行 cargo build --release --locked"
}

$distDir = Join-Path $repoRoot 'dist'
$bundleName = "AutoGUI-v$Version-windows-x64"
$stageDir = Join-Path $distDir $bundleName
$zipPath = Join-Path $distDir "$bundleName.zip"
$shaPath = Join-Path $distDir 'SHA256SUMS.txt'

Write-Host "[2/3] 组装发布目录: $stageDir" -ForegroundColor Cyan
if (Test-Path $stageDir) { Remove-Item -LiteralPath $stageDir -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

Copy-Item -LiteralPath $cliExe -Destination $stageDir
Copy-Item -LiteralPath $companionExe -Destination $stageDir
Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination $stageDir
Copy-Item -LiteralPath (Join-Path $repoRoot 'scripts\setup-codex.ps1') -Destination $stageDir

$startBat = @"
@echo off
chcp 65001 >nul
start "" "%~dp0autogui-companion.exe" %*
"@
$setupBat = @"
@echo off
chcp 65001 >nul
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0setup-codex.ps1" -PrintOtherClients
pause
"@
$quickStart = @"
AutoGUI v$Version (Windows x64 绿色版)
=============================================

三步上手（无需安装 Rust / Node.js）：

1. 解压本压缩包到固定目录（例如 C:\AutoGUI\，不要放在临时目录）。
2. 双击「一键接入Codex.cmd」：
   - 自动将 autogui MCP 写入 %USERPROFILE%\.codex\config.toml（修改前自动备份）
   - 自动启动 AutoGUI 伴侣（平时可关闭主窗口，最小化到右下角系统托盘常驻）
   - 终端里同时会打印 Cursor / Claude Code / Claude Desktop 用的 JSON 配置
3. 重启一次 Codex，对它说：
   “用 autogui 列出我现在打开的窗口”
   看到窗口列表即代表安装成功！

日常使用小贴士：
- 后台不抢鼠标：默认走 Windows 原生无障碍（UIA）后台操作，且开启「工作区保护（背后模式）」，
  浏览器等目标窗口不会最大化抢占屏幕、不会打断你在 Codex 打字。
- 需要操控微信 / 画图 3D 等自绘界面时：点击伴侣面板上的「允许接管：关 -> 开」。
- 随时急停夺回控制权：连按两下 Esc、晃动鼠标、或点击伴侣红色「紧急停止」按钮。
- 自定义审批规则：点伴侣右上角「设置」->「应用规则」，或在审批弹窗点击「本应用以后放行」。

完整文档与源码：https://github.com/wsxtongl/auto_gui
"@

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText((Join-Path $stageDir '启动伴侣.cmd'), $startBat, $utf8NoBom)
[System.IO.File]::WriteAllText((Join-Path $stageDir '一键接入Codex.cmd'), $setupBat, $utf8NoBom)
[System.IO.File]::WriteAllText((Join-Path $stageDir '快速上手.txt'), $quickStart, $utf8NoBom)

Write-Host "[3/3] 压缩并计算 SHA-256: $zipPath" -ForegroundColor Cyan
Compress-Archive -Path "$stageDir\*" -DestinationPath $zipPath -CompressionLevel Optimal

$hashZip = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$hashCli = (Get-FileHash -LiteralPath $cliExe -Algorithm SHA256).Hash.ToLowerInvariant()
$hashComp = (Get-FileHash -LiteralPath $companionExe -Algorithm SHA256).Hash.ToLowerInvariant()

$sums = @(
    "$hashZip  $bundleName.zip"
    "$hashCli  autogui.exe"
    "$hashComp  autogui-companion.exe"
) -join "`r`n"
[System.IO.File]::WriteAllText($shaPath, ($sums + "`r`n"), $utf8NoBom)

$sizeMb = [Math]::Round((Get-Item -LiteralPath $zipPath).Length / 1MB, 2)
Write-Host ''
Write-Host "[完成] 发布包已生成: $zipPath ($sizeMb MB)" -ForegroundColor Green
Write-Host "[完成] 校验文件:     $shaPath" -ForegroundColor Green
Get-Content -LiteralPath $shaPath
