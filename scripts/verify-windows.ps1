<#
.SYNOPSIS
  在真机 Windows 上跑一遍 Lumen 的关键路径，输出一张可贴回来的检查表。

.DESCRIPTION
  Linux 上我们只有交叉编译和 CI 的 `check · windows-latest`（编译 + 单测），
  但下面这些事只有在真机上才看得见：

  * 数据目录独占锁的两条路径（`create_new` 抢锁 + 心跳；陈旧锁接管）；
  * Windows 的路径偏差（盘符、8.3 短名、`\` 与 `/`）；
  * 子进程退出码、`Start-Process` 起停、进程被 `Stop-Process` 硬杀之后的接管；
  * SQLite（bundled）在 Windows 上的 WAL 行为与重启后数据是否还在。

  这个脚本只做**只读与自建自删**的动作：默认在一个临时数据目录里跑，
  不碰 `%LOCALAPPDATA%\lumen`。跑完打印 `通过 N 项 / 失败 M 项`，失败时退出码 1。

.EXAMPLE
  .\scripts\verify-windows.ps1 -Exe .\lumen.exe
  .\scripts\verify-windows.ps1 -Exe .\lumen.exe -DataDir D:\tmp\lumen-verify -Keep
#>
[CmdletBinding()]
param(
    [string]$Exe = ".\lumen.exe",
    [int]$Port = 7799,
    [string]$DataDir = "",
    # 跑完保留临时数据目录（默认删掉），排查问题时很有用
    [switch]$Keep
)

$ErrorActionPreference = "Stop"
$script:pass = 0
$script:fail = 0

function Check($name, $expected, $actual) {
    if ("$expected" -eq "$actual") {
        $script:pass++
        Write-Host ("  [OK]   {0}" -f $name) -ForegroundColor Green
    }
    else {
        $script:fail++
        Write-Host ("  [FAIL] {0}`n         期望：{1}`n         实际：{2}" -f $name, $expected, $actual) -ForegroundColor Red
    }
}

function Section($title) {
    Write-Host ""
    Write-Host $title -ForegroundColor Cyan
}

function Resolve-Exe($path) {
    $full = Resolve-Path -LiteralPath $path -ErrorAction SilentlyContinue
    if (-not $full) { throw "找不到可执行文件：$path（先跑 scripts\release.ps1 或解压 release 包）" }
    return $full.Path
}

function Wait-Health($port, $timeoutSecs = 30) {
    $deadline = (Get-Date).AddSeconds($timeoutSecs)
    while ((Get-Date) -lt $deadline) {
        try {
            $r = Invoke-RestMethod -Uri "http://127.0.0.1:$port/api/health" -TimeoutSec 2
            if ($r.ok) { return $r }
        }
        catch { Start-Sleep -Milliseconds 300 }
    }
    throw "服务在 $timeoutSecs 秒内没有起来（看上面的日志）"
}

$exePath = Resolve-Exe $Exe
if (-not $DataDir) {
    $DataDir = Join-Path ([System.IO.Path]::GetTempPath()) ("lumen-verify-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
}
$DataDir = [System.IO.Path]::GetFullPath($DataDir)
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
$log = Join-Path $DataDir "verify.log"

Write-Host "Lumen Windows 真机校验" -ForegroundColor White
Write-Host ("  可执行文件：{0}" -f $exePath)
Write-Host ("  数据目录  ：{0}" -f $DataDir)
Write-Host ("  端口      ：{0}" -f $Port)

# ---------------------------------------------------------------- 1. 单独跑 CLI
Section "1. CLI 能在 Windows 上跑起来（不启服务）"
$version = & $exePath --version 2>&1 | Out-String
Check "lumen --version 有版本号" "True" ($version -match "lumen \d+\.\d+\.\d+")

# doctor 读的是同一个数据目录；这里库还不存在，应该仍然退 0（不是崩）
$env:LUMEN_DATA_DIR = $DataDir
& $exePath doctor --json 2>$null | Out-Null
Check "doctor --json 在空数据目录上退出码 0" "0" $LASTEXITCODE

# ---------------------------------------------------------------- 2. 起服务
Section "2. 起服务、健康检查、写一条会话"
$env:LUMEN_HOST = "127.0.0.1"
$env:LUMEN_PORT = "$Port"
$env:LUMEN_OPEN = "0"
$proc = Start-Process -FilePath $exePath -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.err" -WindowStyle Hidden
try {
    $health = Wait-Health $Port
    Check "health.version 与 --version 一致" "True" ($version -match [regex]::Escape($health.version))
    Check "health.ok" "True" "$($health.ok)"

    $base = "http://127.0.0.1:$Port/api"
    $session = Invoke-RestMethod -Uri "$base/sessions" -Method Post -ContentType "application/json" -Body (@{ title = "Windows 校验" } | ConvertTo-Json)
    Check "新建会话返回 id" "True" ([bool]$session.id)

    # 3. 独占锁：第二个进程应当以退出码 3 退出，而不是把库开两遍
    Section "3. 数据目录独占锁（第二个进程退出码 3）"
    $second = Start-Process -FilePath $exePath -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $TEMP "lumen-second.log") -RedirectStandardError (Join-Path $TEMP "lumen-second.err")
    $null = $second.WaitForExit(15000)
    Check "第二个实例退出码" "3" $second.ExitCode
    Check "第一个实例仍在跑" "True" (-not $proc.HasExited)
}
finally {
    if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force; Start-Sleep -Milliseconds 500 }
}

# ---------------------------------------------------------------- 4. 硬杀后能接管
Section "4. 进程被硬杀之后能接管陈旧锁，且数据还在"
$proc2 = Start-Process -FilePath $exePath -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.err" -WindowStyle Hidden
try {
    $null = Wait-Health $Port
    $sessions = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/sessions"
    $found = @($sessions | Where-Object { $_.title -eq "Windows 校验" }).Count
    Check "重启后会话还在（WAL 落盘）" "1" $found

    $skill = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/skills/verify-skill" -Method Put -ContentType "application/json" `
        -Body (@{ description = "Windows 校验夹具"; body = "## 步骤`n1. 读一遍。" } | ConvertTo-Json)
    Check "写入技能成功" "verify-skill" $skill.skill.summary.name

    $draft = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/skills/drafts" -Method Post -ContentType "application/json" `
        -Body (@{ name = "verify-draft"; description = "候选"; body = "## 草稿" } | ConvertTo-Json)
    Check "写候选技能成功" "verify-draft" $draft.name
    $bucket = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/skills/drafts?bucket=fresh"
    Check "候选按分档过滤（fresh）" "1" $bucket.count

    # 索引在 Windows 上要能建立并用文件元数据判断变化：mtime 精度、路径大小写都不同。
    $hit = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/skills/search?q=%E6%A0%A1%E9%AA%8C&limit=5"
    Check "检索能命中刚写的技能" "1" (@($hit.hits | Where-Object { $_.name -eq "verify-skill" }).Count)
    $stats = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/skills/index"
    Check "索引统计有 docs" "True" ($stats.docs -ge 1)
}
finally {
    if (-not $proc2.HasExited) { Stop-Process -Id $proc2.Id -Force; Start-Sleep -Milliseconds 500 }
}

# ---------------------------------------------------------------- 5. CLI 读同一份数据
Section "5. CLI 读同一份数据（路径拼接在 Windows 上也对）"
$json = & $exePath skill list --json 2>$null | Out-String
Check "CLI 能看到刚才写的技能" "True" ($json -match "verify-skill")
$draftsJson = & $exePath skill drafts --json 2>$null | Out-String
Check "CLI 能看到候选（bucket 字段在）" "True" ($draftsJson -match '"bucket"')

# ---------------------------------------------------------------- 6. doctor 有真数据时的形状
Section "6. doctor 在真数据上的形状"
$doctor = & $exePath doctor --json 2>$null | Out-String | ConvertFrom-Json
Check "doctor 有 checks 数组" "True" (@($doctor.checks).Count -gt 0)
Check "doctor summary 有 ok 字段" "True" ($null -ne $doctor.summary.ok)

if (-not $Keep) {
    Remove-Item -Recurse -Force $DataDir -ErrorAction SilentlyContinue
}
else {
    Write-Host ("`n数据目录保留在：{0}" -f $DataDir)
}

Write-Host ""
$color = if ($script:fail -eq 0) { "Green" } else { "Red" }
Write-Host ("通过 {0} 项，失败 {1} 项" -f $script:pass, $script:fail) -ForegroundColor $color
if ($script:fail -gt 0) { exit 1 }
exit 0
