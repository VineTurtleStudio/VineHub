<#
.SYNOPSIS
  P4.2 VineHub 桌面安装包一键打包（NSIS + MSI）。

.DESCRIPTION
  步骤：
    1. cargo build --release 六个 sidecar（vine-pulse/press/sync/curator/palma-cursor/seal）
    2. 产物拷贝到 src-tauri/binaries/{exe}-x86_64-pc-windows-msvc.exe（Tauri externalBin 命名约定）
    3. 四个 web 面板前端（press/sync/curator/cursor）npm build，dist 拷入 src-tauri/resources/plugins/{id}/dist
    4. 依据仓库 plugins/*/plugin.json 生成安装版 manifest（entry 改裸 exe 文件名；vinePulse 面板置空，hub 用原生 PulsePanel）
    5. npm run tauri build → bundle/ 下产出 NSIS exe 与 MSI

  产出：
    apps/vine-hub/src-tauri/binaries/          （构建产物，已 gitignore）
    apps/vine-hub/src-tauri/resources/plugins/ （构建产物，已 gitignore）
    apps/vine-hub/src-tauri/target/release/bundle/{nsis,msi}/

.NOTES
  - vine.ferry 已封存，不打包。
  - 首次打包 Tauri 会从 GitHub 下载 NSIS/WiX 工具链缓存到 %LOCALAPPDATA%\tauri；
    离线环境可手动放置（见根 README）。
  - 本脚本含中文，必须保存为 UTF-8 with BOM（PowerShell 5.1 解析）。
#>
[CmdletBinding()]
param(
    [switch]$SkipFrontends   # 跳过 web 前端构建（resources 已就绪时用）
)

$ErrorActionPreference = 'Stop'

function Write-Step([string]$msg) { Write-Host "==> $msg" -ForegroundColor Cyan }

$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\..')).Path
$HubDir   = Join-Path $RepoRoot 'apps\vine-hub'
$SrcTauri = Join-Path $HubDir 'src-tauri'
$Binaries = Join-Path $SrcTauri 'binaries'
$ResPlugins = Join-Path $SrcTauri 'resources\plugins'
$Triple = 'x86_64-pc-windows-msvc'

$Sidecars = @(
    @{ Pkg = 'vine-pulse';        Exe = 'vine-pulse.exe';        Manifest = 'vine.pulse' },
    @{ Pkg = 'vine-press';        Exe = 'vine-press.exe';        Manifest = 'vine.press' },
    @{ Pkg = 'vinesync';          Exe = 'vinesync.exe';          Manifest = 'vine.sync' },
    @{ Pkg = 'vine-curator';      Exe = 'vine-curator.exe';      Manifest = 'vine.curator' },
    @{ Pkg = 'vine-palma-cursor'; Exe = 'vine-palma-cursor.exe'; Manifest = 'vine.cursor' },
    @{ Pkg = 'vine-seal';         Exe = 'vine-seal.exe';         Manifest = 'vine.seal' }
)

# ---------- 1. release 构建 sidecar ----------
Write-Step 'cargo build --release（六个 sidecar）'
$pkgArgs = $Sidecars | ForEach-Object { '-p'; $_.Pkg }
cargo build --release @pkgArgs
if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（exit $LASTEXITCODE）" }

New-Item -ItemType Directory -Force -Path $Binaries | Out-Null
foreach ($s in $Sidecars) {
    $src = Join-Path $RepoRoot "target\release\$($s.Exe)"
    if (-not (Test-Path $src)) { throw "缺少构建产物: $src" }
    $dst = Join-Path $Binaries "$($s.Exe -replace '\.exe$','')-$Triple.exe"
    Copy-Item $src $dst -Force
    Write-Host "    $(Split-Path -Leaf $dst) ✓"
}

# ---------- 2. web 前端构建 + dist 拷贝 ----------
$WebApps = @(
    @{ App = 'vinePress';   Manifest = 'vine.press' },
    @{ App = 'vineSync';    Manifest = 'vine.sync' },
    @{ App = 'vineCurator'; Manifest = 'vine.curator' },
    @{ App = 'VinePalmaCursor'; Manifest = 'vine.cursor' }
)

if (-not $SkipFrontends) {
    foreach ($w in $WebApps) {
        $appDir = Join-Path $RepoRoot "apps\$($w.App)"
        Write-Step "前端构建 $($w.App)"
        if (-not (Test-Path (Join-Path $appDir 'node_modules'))) {
            Push-Location $appDir
            npm.cmd install
            Pop-Location
            if ($LASTEXITCODE -ne 0) { throw "npm install 失败: $($w.App)" }
        }
        Push-Location $appDir
        npm.cmd run build
        Pop-Location
        if ($LASTEXITCODE -ne 0) { throw "前端构建失败: $($w.App)" }

        $distSrc = Join-Path $appDir 'dist'
        if (-not (Test-Path $distSrc)) { throw "缺少 dist: $distSrc" }
        $distDst = Join-Path $ResPlugins "$($w.Manifest)\dist"
        New-Item -ItemType Directory -Force -Path $distDst | Out-Null
        Copy-Item "$distSrc\*" $distDst -Recurse -Force
    }
}

# ---------- 3. 生成安装版 manifest ----------
Write-Step '生成安装版 plugin.json（entry → 裸 exe 文件名）'
$RepoPlugins = Join-Path $RepoRoot 'plugins'
foreach ($s in $Sidecars) {
    $src = Join-Path $RepoPlugins "$($s.Manifest)\plugin.json"
    if (-not (Test-Path $src)) { throw "缺少 manifest: $src" }
    $json = Get-Content -LiteralPath $src -Raw -Encoding UTF8

    # entry 改为裸文件名（安装版由注册表 exe 目录回退解析）
    $basename = $s.Exe
    $json = $json -replace '"entry"\s*:\s*"[^"]*"', ('"entry": "' + $basename + '"')

    # vinePulse 为原生面板：安装版 manifest 不声明 dist 面板
    if ($s.Manifest -eq 'vine.pulse') {
        $m = $json | ConvertFrom-Json
        $m.panels = @()
        $json = $m | ConvertTo-Json -Depth 10
    }

    $dst = Join-Path $ResPlugins "$($s.Manifest)\plugin.json"
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
    # JSON 重写用 UTF8 无 BOM 即可（内容为 ASCII + 中文标题；Tauri/serde 按 UTF-8 读）
    [System.IO.File]::WriteAllText($dst, $json, (New-Object System.Text.UTF8Encoding($false)))
}

# ---------- 4. tauri build ----------
# bundle 配置走 overlay（tauri.bundle.conf.json）：日常 dev 构建不校验 externalBin 存在性
Write-Step 'npm run tauri build（NSIS + MSI，overlay tauri.bundle.conf.json）'
Push-Location $HubDir
npm.cmd run tauri build -- --config src-tauri\tauri.bundle.conf.json
Pop-Location
if ($LASTEXITCODE -ne 0) { throw "tauri build 失败（exit $LASTEXITCODE）" }

$bundleDir = Join-Path $RepoRoot 'target\release\bundle'
Write-Host ''
Write-Host '打包完成，产物：' -ForegroundColor Green
Get-ChildItem -Path $bundleDir -Include '*.exe','*.msi' -Recurse |
    ForEach-Object { Write-Host ("    " + $_.FullName) }
