<#
.SYNOPSIS
    AutoGUI Windows 一键接入脚本：自动将 autogui MCP 写入 Codex config.toml，并启动 AutoGUI 伴侣。
.DESCRIPTION
    支持直接放在 Release 压缩包根目录运行，也支持在源码仓库的 scripts\ 目录下运行。
    不会覆盖您现有的其他 Codex 配置，修改前会自动生成 .bak 备份。
#>
param(
    [switch]$NoStartCompanion,
    [switch]$AddStartup,
    [switch]$PrintOtherClients
)

$ErrorActionPreference = 'Stop'

function Resolve-AutoGuiBinaries {
    $scriptDir = Split-Path -Parent $PSCommandPath
    $candidates = @(
        $scriptDir,
        (Join-Path (Split-Path -Parent $scriptDir) 'target\release')
    )
    foreach ($dir in $candidates) {
        $cli = Join-Path $dir 'autogui.exe'
        if (Test-Path -LiteralPath $cli) {
            return [PSCustomObject]@{
                Dir       = (Resolve-Path -LiteralPath $dir).Path
                Cli       = (Resolve-Path -LiteralPath $cli).Path
                Companion = (Join-Path (Resolve-Path -LiteralPath $dir).Path 'autogui-companion.exe')
            }
        }
    }
    throw "未找到 autogui.exe。请将本脚本与 autogui.exe 放在同一解压目录，或先在源码根目录运行 cargo build --release。"
}

function Update-CodexConfig {
    param([string]$CliPath)

    $codexDir = Join-Path $env:USERPROFILE '.codex'
    $configPath = Join-Path $codexDir 'config.toml'
    if (-not (Test-Path -LiteralPath $codexDir)) {
        New-Item -ItemType Directory -Path $codexDir -Force | Out-Null
    }

    $normalizedCli = $CliPath -replace '\\', '/'
    $block = @(
        '[mcp_servers.autogui]'
        "command = `"$normalizedCli`""
        'args = ["mcp"]'
    ) -join "`r`n"

    if (Test-Path -LiteralPath $configPath) {
        $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
        $backupPath = "$configPath.bak.$stamp"
        Copy-Item -LiteralPath $configPath -Destination $backupPath -Force
        Write-Host "[备份] 已备份原配置至: $backupPath" -ForegroundColor DarkGray

        $raw = Get-Content -LiteralPath $configPath -Raw -Encoding UTF8
        if ($null -eq $raw) { $raw = '' }

        $pattern = '(?ms)^\[mcp_servers\.autogui\]\r?\n.*?(?=^\[|\z)'
        if ([regex]::IsMatch($raw, $pattern)) {
            $updated = [regex]::Replace($raw, $pattern, ($block + "`r`n`r`n"), 1)
        } else {
            $sep = if ($raw.Length -gt 0 -and -not $raw.EndsWith("`n")) { "`r`n`r`n" } elseif ($raw.Length -gt 0) { "`r`n" } else { '' }
            $updated = $raw + $sep + $block + "`r`n"
        }
    } else {
        $updated = $block + "`r`n"
    }

    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($configPath, $updated, $utf8NoBom)
    Write-Host "[完成] 已写入 Codex MCP 配置: $configPath" -ForegroundColor Green
    Write-Host "       command = `"$normalizedCli`"" -ForegroundColor Gray
    Write-Host '       args    = ["mcp"]' -ForegroundColor Gray
}

function Register-StartupShortcut {
    param([string]$CompanionPath)

    if (-not (Test-Path -LiteralPath $CompanionPath)) { return }
    $startupDir = [Environment]::GetFolderPath('Startup')
    $lnkPath = Join-Path $startupDir 'AutoGUI Companion.lnk'
    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($lnkPath)
    $sc.TargetPath = $CompanionPath
    $sc.Arguments = '--tray'
    $sc.WorkingDirectory = Split-Path -Parent $CompanionPath
    $sc.Description = 'AutoGUI Companion (Tray)'
    $sc.Save()
    Write-Host "[完成] 已添加开机自启（静默托盘模式）: $lnkPath" -ForegroundColor Green
}

Write-Host '=============================================' -ForegroundColor Cyan
Write-Host '  AutoGUI Windows 一键配置 (Codex MCP 底座)' -ForegroundColor Cyan
Write-Host '=============================================' -ForegroundColor Cyan
Write-Host ''

$bins = Resolve-AutoGuiBinaries
Write-Host "[定位] 程序目录: $($bins.Dir)" -ForegroundColor Gray

Update-CodexConfig -CliPath $bins.Cli

if ($AddStartup) {
    Register-StartupShortcut -CompanionPath $bins.Companion
}

if (-not $NoStartCompanion -and (Test-Path -LiteralPath $bins.Companion)) {
    $running = Get-Process -Name 'autogui-companion' -ErrorAction SilentlyContinue
    if ($running) {
        Write-Host '[伴侣] AutoGUI Companion 已在运行中（可从右下角系统托盘打开）。' -ForegroundColor Yellow
    } else {
        Start-Process -FilePath $bins.Companion -WorkingDirectory $bins.Dir
        Write-Host '[伴侣] 已启动 AutoGUI Companion（首次打开主面板，关闭窗口后常驻右下角托盘）。' -ForegroundColor Green
    }
}

if ($PrintOtherClients) {
    $jsonPath = $bins.Cli -replace '\\', '\\'
    Write-Host ''
    Write-Host '--- Cursor / Claude Desktop / Claude Code 参考配置 ---' -ForegroundColor Cyan
    Write-Host @"
{
  "mcpServers": {
    "autogui": {
      "command": "$jsonPath",
      "args": ["mcp"]
    }
  }
}
"@
}

Write-Host ''
Write-Host '下一步：' -ForegroundColor Cyan
Write-Host '  1. 重启一次 Codex（Desktop 或 CLI），使新 MCP 配置生效。'
Write-Host '  2. 在对话框里输入：“用 autogui 列出我现在打开的窗口” 测试连通。'
Write-Host '  3. 默认开启后台安全模式与「背后保护」，如需操控微信/画图等软件请在伴侣面板打开「允许接管」。'
Write-Host ''
