#Requires -Version 5.1
<#
.SYNOPSIS
    Lumen 开发启动脚本（Windows / PowerShell）。

.DESCRIPTION
    web/dist 缺失时先安装前端依赖并构建，再 cargo run 启动后端。
    其余参数原样透传给 lumen-server。

.EXAMPLE
    .\scripts\dev.ps1

.EXAMPLE
    .\scripts\dev.ps1 -NoWeb

.EXAMPLE
    .\scripts\dev.ps1 -- --port 8080 --open
#>
[CmdletBinding()]
param(
    # 跳过前端构建，直接启动后端（需要已有 web/dist/index.html）
    [switch]$NoWeb,

    # 透传给 lumen-server 的参数
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ServerArgs
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    function Write-Info([string]$Message) { Write-Host "[lumen] $Message" -ForegroundColor Cyan }
    function Write-Warn([string]$Message) { Write-Host "[lumen] $Message" -ForegroundColor Yellow }
    function Fail([string]$Message) { Write-Host "[lumen] $Message" -ForegroundColor Red; exit 1 }

    function Assert-Command([string]$Name) {
        if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
            Fail "缺少命令：$Name（请先安装并在 PATH 中可用）"
        }
    }

    # ------------------------------- 前端 ----------------------------------
    if (-not $NoWeb) {
        if (Test-Path (Join-Path 'web' 'dist/index.html')) {
            Write-Info 'web/dist 已存在，跳过前端构建（需要重建请运行 pnpm --dir web build）'
        }
        else {
            Assert-Command 'pnpm'
            Write-Info '安装前端依赖…'
            if (Test-Path (Join-Path 'web' 'pnpm-lock.yaml')) {
                & pnpm --dir web install --frozen-lockfile
            }
            else {
                Write-Warn '未找到 web/pnpm-lock.yaml，退回普通安装'
                & pnpm --dir web install
            }
            if ($LASTEXITCODE -ne 0) { Fail '前端依赖安装失败' }

            Write-Info '构建前端…'
            & pnpm --dir web build
            if ($LASTEXITCODE -ne 0) { Fail '前端构建失败' }
        }
    }
    elseif (-not (Test-Path (Join-Path 'web' 'dist/index.html'))) {
        Fail '-NoWeb 需要已有的 web/dist/index.html；请先运行 pnpm --dir web build'
    }

    # ------------------------------- 后端 ----------------------------------
    Assert-Command 'cargo'
    $cargoArgs = @('run', '-p', 'lumen-server')
    if ($ServerArgs -and $ServerArgs.Count -gt 0) {
        $cargoArgs += '--'
        $cargoArgs += $ServerArgs
    }

    Write-Info '启动 lumen-server（cargo run，Ctrl+C 退出）'
    & cargo @cargoArgs
    exit $LASTEXITCODE
}
finally {
    Pop-Location
}