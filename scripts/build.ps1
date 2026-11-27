#Requires -Version 5.1
<#
.SYNOPSIS
    Lumen 发布构建脚本（Windows / PowerShell）：前端产物 + 单个 release 二进制。

.DESCRIPTION
    产物：target\release\lumen.exe（指定 -Target 时为
    target\<triple>\release\lumen.exe）。

.EXAMPLE
    .\scripts\build.ps1

.EXAMPLE
    .\scripts\build.ps1 -NoWeb

.EXAMPLE
    .\scripts\build.ps1 -Target x86_64-pc-windows-msvc
#>
[CmdletBinding()]
param(
    # 跳过前端构建，直接使用现有 web/dist
    [switch]$NoWeb,

    # 目标三元组，如 x86_64-pc-windows-msvc（需已安装对应 target 与链接器）
    [string]$Target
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

        # rust-embed 在编译期读取 web/dist，因此必须先构建前端
        Write-Info '构建前端（web/dist）…'
        & pnpm --dir web build
        if ($LASTEXITCODE -ne 0) { Fail '前端构建失败' }
    }
    elseif (-not (Test-Path (Join-Path 'web' 'dist/index.html'))) {
        Fail '-NoWeb 需要已有的 web/dist/index.html'
    }
    else {
        Write-Info '跳过前端构建，复用现有 web/dist'
    }

    # ------------------------------- 后端 ----------------------------------
    Assert-Command 'cargo'
    $cargoArgs = @('build', '--release', '-p', 'lumen-server')
    $binDir = 'target'
    if ($Target) {
        $cargoArgs += @('--target', $Target)
        $binDir = "target/$Target"
        Write-Info "目标平台：$Target"
    }

    Write-Info '编译 lumen-server（release）…'
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { Fail 'cargo build 失败' }

    # ------------------------------- 结果 ----------------------------------
    $bin = Join-Path $binDir 'release/lumen.exe'
    if (-not (Test-Path $bin)) {
        $bin = Join-Path $binDir 'release/lumen'
    }
    if (-not (Test-Path $bin)) {
        Fail "找不到构建产物：$binDir\release\lumen.exe"
    }

    $item = Get-Item $bin
    $megabytes = [math]::Round($item.Length / 1MB, 1)

    Write-Info '构建完成'
    Write-Host "  产物：$($item.FullName)"
    Write-Host "  体积：$megabytes MB（$($item.Length) 字节）"
    Write-Host "  运行：$($item.FullName) --open"
}
finally {
    Pop-Location
}