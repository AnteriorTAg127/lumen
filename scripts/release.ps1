#Requires -Version 5.1
<#
.SYNOPSIS
    Lumen 发布脚本（Windows / PowerShell）：校验版本号 -> 创建**本地** tag -> 提示 push。

.DESCRIPTION
    本脚本不会执行 git push，推送需要你确认后手动完成：
        git push origin v0.2.0
    推送后 GitHub Actions（.github/workflows/release.yml）会自动构建并上传产物。

.EXAMPLE
    .\scripts\release.ps1 0.2.0

.EXAMPLE
    .\scripts\release.ps1 v0.2.0
#>
[CmdletBinding()]
param(
    # 版本号，例如 0.2.0 / 1.0.0-rc.1（可带前导 v）
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Version
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    function Write-Info([string]$Message) { Write-Host "[lumen] $Message" -ForegroundColor Cyan }
    function Write-Warn([string]$Message) { Write-Host "[lumen] $Message" -ForegroundColor Yellow }
    function Fail([string]$Message) { Write-Host "[lumen] $Message" -ForegroundColor Red; exit 1 }

    # 允许写成 v0.2.0，统一去掉前缀
    $Version = $Version -replace '^v', ''
    if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$') {
        Fail "版本号不合法：$Version（期望 0.2.0 或 1.0.0-rc.1 这类形式）"
    }
    $tag = "v$Version"

    # ------------------------------- 环境校验 ------------------------------
    if (-not (Get-Command 'git' -ErrorAction SilentlyContinue)) {
        Fail '缺少命令：git'
    }

    & git rev-parse --is-inside-work-tree *> $null
    if ($LASTEXITCODE -ne 0) {
        Fail '当前目录不是 git 仓库，无法打 tag'
    }

    & git rev-parse -q --verify "refs/tags/$tag" *> $null
    if ($LASTEXITCODE -eq 0) {
        Fail "tag 已存在：$tag（如需重打：git tag -d $tag）"
    }

    # Cargo.toml 的 workspace 版本应与 tag 一致，否则产物版本会误导用户
    $cargoToml = Get-Content -Path 'Cargo.toml' -Raw
    if ($cargoToml -match '(?ms)^\[workspace\.package\][^\[]*?^version\s*=\s*"([^"]+)"') {
        $cargoVersion = $Matches[1]
        if ($cargoVersion -ne $Version) {
            Write-Warn "Cargo.toml 的 workspace 版本是 $cargoVersion，与 $Version 不一致"
            Write-Warn '建议先更新根 Cargo.toml 的 [workspace.package] version 再打 tag'
        }
    }

    $dirty = & git status --porcelain
    if ($dirty) {
        Write-Warn '工作区有未提交的改动，tag 会指向当前 HEAD，请确认这是你要发布的提交'
    }

    $headShort = (& git rev-parse --short HEAD).Trim()
    $headSubject = (& git log -1 --pretty=%s).Trim()
    Write-Info "HEAD：$headShort $headSubject"

    # ------------------------------- 打 tag --------------------------------
    & git tag -a $tag -m "Lumen $tag"
    if ($LASTEXITCODE -ne 0) { Fail '创建 tag 失败' }
    Write-Info "已创建本地 tag：$tag"

    # ------------------------------- 后续步骤 ------------------------------
    Write-Host ''
    Write-Host '下一步（脚本不会替你推送）：'
    Write-Host "  git push origin $tag"
    Write-Host ''
    Write-Host '推送后 CI 会：'
    Write-Host '  1. 构建前端 web/dist'
    Write-Host '  2. 构建 Linux (gnu) / Windows (msvc) 二进制并内嵌前端'
    Write-Host "  3. 打包 lumen-$Version-x86_64-linux.tar.gz、lumen-$Version-x86_64-windows.zip"
    Write-Host '  4. 上传到 GitHub Release'
    Write-Host ''
    Write-Host "如需撤销：git tag -d $tag"
}
finally {
    Pop-Location
}