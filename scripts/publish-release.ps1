#requires -Version 7
<#
.SYNOPSIS
  应用发版：打两个 zip（标准版 + 便携版）→ 生成 update.json + Ed25519 签名 →
  经 scripts/upload-release.ps1 上传到分发服务器，并保留 `releases/win-x64/` 下最近 2 版。
  传入 -MacX64Zip / -MacArm64Zip（release-macos.yml 的 .app.zip 产物）时，
  同一份 update.json 追加 macos-x86_64 / macos-aarch64 条目。

.DESCRIPTION
  配合客户端自研 updater.rs（方案 A）：
    - update.json 是客户端唯一安全根（Ed25519 验签后才可信），其内 sha256 背书 zip 下载物；
    - 便携版（exe 旁有 portable 标志）优先取 portableUrl / portableSha256，标准版取 url / sha256。
    - macOS 按架构分键：macos-aarch64（Apple Silicon）/ macos-x86_64（Intel），
      产物是 .app.zip，没有便携版概念（恒取 url / sha256 / size）。

.PARAMETER ExePath
  新版本 exe（Release 构建产物，如 src-tauri\target\release\x-hub.exe）。
.PARAMETER Version
  新版本号（如 0.4.0，须与 package.json/tauri.conf.json 一致）。
.PARAMETER SignKey
  Ed25519 私钥 PEM 路径（默认取环境变量 XHUB_SIGNING_KEY；与市场清单同一把密钥即可）。
.PARAMETER Notes
  版本说明，写进 update.json.notes（缺省自动取 RELEASE_NOTES.md 最新一节的完整内容；
  客户端更新弹窗原样展示、空间不够可滚动）。
.PARAMETER MinimumUpgradable
  可升级的最低版本下限（跳级保护；默认 0.1.0）。
.PARAMETER BaseUrl
  应用发布根 URL，默认取环境变量 XHUB_DIST_BASE_URL（如 http://IP:8080）拼 /releases；两者都缺则报错。
.PARAMETER OutDir
  本地产物目录，默认 <仓库>/dist-release。
.PARAMETER MacX64Zip
  可选：Intel（x86_64）macOS 更新包 x-hub-<ver>-mac-x64.app.zip（release-macos.yml 产物）。
.PARAMETER MacArm64Zip
  可选：Apple Silicon（aarch64）macOS 更新包 x-hub-<ver>-mac-arm64.app.zip（release-macos.yml 产物）。

.EXAMPLE
  ./scripts/publish-release.ps1 -ExePath src-tauri\target\release\x-hub.exe -Version 0.4.0 -SignKey <私钥文件> -Notes "v0.4.0: 新增应用自动升级"
.EXAMPLE
  ./scripts/publish-release.ps1 -ExePath src-tauri\target\release\x-hub.exe -Version 0.11.4 -SignKey <私钥文件> `
    -MacX64Zip .\mac-artifacts\x-hub-0.11.4-mac-x64.app.zip -MacArm64Zip .\mac-artifacts\x-hub-0.11.4-mac-arm64.app.zip
#>
param(
  [Parameter(Mandatory = $true)][string]$ExePath,
  [Parameter(Mandatory = $true)][string]$Version,
  [string]$SignKey = $env:XHUB_SIGNING_KEY,
  [string]$Notes = '',
  [string]$MinimumUpgradable = '0.1.0',
  [string]$BaseUrl = $(if ($env:XHUB_DIST_BASE_URL) { "$($env:XHUB_DIST_BASE_URL.TrimEnd('/'))/releases" } else { '' }),
  [string]$OutDir = (Join-Path $PSScriptRoot '..\dist-release'),
  [string]$MacX64Zip = '',
  [string]$MacArm64Zip = ''
)

$ErrorActionPreference = 'Stop'

# ---------- 校验入参 ----------
if (-not (Test-Path -LiteralPath $ExePath)) { throw "未找到 exe: $ExePath" }
if ((Get-Item -LiteralPath $ExePath).Extension -ne '.exe') { throw "ExePath 需为 .exe 文件" }
if (-not ($Version -match '^\d+\.\d+\.\d+$')) { throw "Version 需为语义化版本（x.y.z），实际: $Version" }
if (-not $SignKey -and -not (Test-Path -LiteralPath $SignKey)) { throw '缺少签名私钥：请用 -SignKey 指定或设置环境变量 XHUB_SIGNING_KEY' }
if (-not $BaseUrl) { throw '未指定发布根 URL：请用 -BaseUrl 传入或设置环境变量 XHUB_DIST_BASE_URL' }
if (-not (Get-Command node -ErrorAction SilentlyContinue)) { throw '需要 Node.js（用于 Ed25519 签名）' }

# ---------- 版本说明：缺省取 RELEASE_NOTES.md 最新一节的完整内容 ----------
# 客户端更新弹窗会原样展示 notes（空间不够可滚动），发版不再手写摘要——
# 手写摘要 = 用户在弹窗里只能看到一句概括；要写别的摘要时仍可用 -Notes 覆盖。
if (-not $Notes.Trim()) {
  $releaseNotesPath = Join-Path $PSScriptRoot '..\RELEASE_NOTES.md'
  if (Test-Path -LiteralPath $releaseNotesPath) {
    $sectionLines = @()
    $inFirstSection = $false
    foreach ($line in (Get-Content -LiteralPath $releaseNotesPath)) {
      if ($line -match '^#\s') {
        if ($inFirstSection) { break }   # 第二个一级标题 = 第一节结束
        $inFirstSection = $true          # 第一个一级标题 = 最新一节开始
        continue
      }
      if ($inFirstSection) { $sectionLines += $line }
    }
    $Notes = (($sectionLines -join "`n").Trim())
  }
  if (-not $Notes.Trim()) {
    Write-Warning '未能从 RELEASE_NOTES.md 提取最新一节（缺文件或为空），notes 将为空串'
  } else {
    Write-Host "notes 取自 RELEASE_NOTES.md 最新一节（$($Notes.Length) 字符）"
  }
}

# ---------- 目录 ----------
$winDir = Join-Path $OutDir 'win-x64'
$pkgDir = Join-Path $OutDir 'packages'
New-Item -ItemType Directory -Force -Path $winDir, $pkgDir | Out-Null

$exeName = [System.IO.Path]::GetFileName($ExePath)

function New-Zip {
  param([string]$SrcPath, [string]$ZipPath, [switch]$AddPortableMarker)
  # Compress-Archive 会包含父目录结构，这里先复制到临时目录再打包，保证 zip 根即文件
  $tmp = Join-Path $env:TEMP "xhub-rel-$([guid]::NewGuid().ToString('N'))"
  New-Item -ItemType Directory -Force -Path $tmp | Out-Null
  Copy-Item -LiteralPath $SrcPath -Destination $tmp -Force
  if ($AddPortableMarker) {
    New-Item -ItemType File -Path (Join-Path $tmp 'portable') -Force | Out-Null
  }
  if (Test-Path $ZipPath) { Remove-Item -LiteralPath $ZipPath -Force }
  Compress-Archive -Path (Join-Path $tmp '*') -DestinationPath $ZipPath -CompressionLevel Optimal
  Remove-Item -Recurse -Force $tmp
}

# 标准版 zip（可改名，保持 x-hub.exe 名称）
$stdZip = Join-Path $winDir "x-hub-$Version-win-x64.zip"
New-Zip -SrcPath $ExePath -ZipPath $stdZip
# 便携版 zip（含 portable 标志，随 exe 同目录放置）
$portableZip = Join-Path $winDir "x-hub-$Version-win-x64-portable.zip"
New-Zip -SrcPath $ExePath -ZipPath $portableZip -AddPortableMarker

$stdSha = (Get-FileHash -LiteralPath $stdZip -Algorithm SHA256).Hash.ToLowerInvariant()
$stdSize = (Get-Item -LiteralPath $stdZip).Length
$portableSha = (Get-FileHash -LiteralPath $portableZip -Algorithm SHA256).Hash.ToLowerInvariant()
$portableSize = (Get-Item -LiteralPath $portableZip).Length

# ---------- macOS 更新包（可选：CI release-macos.yml 的 .app.zip 产物） ----------
# 键名与客户端 src-tauri/src/updater.rs::platform_key 一一对应，不能写错：
#   macos-aarch64 ← x-hub-<ver>-mac-arm64.app.zip（Apple Silicon）
#   macos-x86_64  ← x-hub-<ver>-mac-x64.app.zip（Intel）
# 两个 .app.zip 相互不能通用，缺哪一个就只写哪一个平台的条目（该平台该版本无更新）。
$macPlatforms = [ordered]@{}
$macSpecs = @(
  @{ Key = 'macos-x86_64';  Arch = 'x64';   Dir = 'mac-x64';   Zip = $MacX64Zip }
  @{ Key = 'macos-aarch64'; Arch = 'arm64'; Dir = 'mac-arm64'; Zip = $MacArm64Zip }
)
Add-Type -AssemblyName System.IO.Compression.FileSystem
foreach ($spec in $macSpecs) {
  if (-not $spec.Zip) { continue }
  if (-not (Test-Path -LiteralPath $spec.Zip -PathType Leaf)) { throw "未找到 macOS 更新包: $($spec.Zip)" }
  if ([System.IO.Path]::GetExtension($spec.Zip) -ne '.zip') { throw "macOS 更新包需为 .zip: $($spec.Zip)" }
  # 结构预检：更新器 locate_new_bundle 只认「根或一层子目录里的 .app」——对不上会静默跳过更新，
  # 所以在发布端就拦下（ditto --keepParent 产出的正是 x-hub.app/Contents/...）。
  # 顺带读主程序的 Mach-O 头核对架构：x64 / arm64 两个包互不通用，拿错文件就是「合法清单
  # 但装不上」——发布端当场报错比客户端折腾半天强。
  $zip = [System.IO.Compression.ZipFile]::OpenRead($spec.Zip)
  try {
    $hasBundle = @($zip.Entries | Where-Object {
      $_.FullName -match '^(?:[^/]+/)?[^/]+\.app/Contents/Info\.plist$'
    }).Count -gt 0
    $mainEntry = $zip.Entries | Where-Object {
      $_.FullName -match '^(?:[^/]+/)?[^/]+\.app/Contents/MacOS/[^/]+$'
    } | Select-Object -First 1
    $archOk = $true
    if ($mainEntry) {
      $stream = $mainEntry.Open()
      try {
        $buf = New-Object byte[] 8
        [void]$stream.Read($buf, 0, 8)
      } finally { $stream.Dispose() }
      $magic = [BitConverter]::ToUInt32($buf, 0)
      $cpu = [BitConverter]::ToUInt32($buf, 4)
      # 十进制字面量：PowerShell 把 0xFEEDFACF 解析成负 Int32，与 UInt32 比较永远不等
      if ($magic -eq 4277009103) {   # 0xFEEDFACF 64 位小端 Mach-O（fat/universal 的大端 magic 不走此判）
        $expect = if ($spec.Arch -eq 'arm64') { 0x0100000C } else { 0x01000007 }
        if ($cpu -ne $expect) { $archOk = $false }
      }
    }
  } finally { $zip.Dispose() }
  if (-not $hasBundle) { throw "macOS 更新包结构不对（根或一层子目录下应含 *.app/Contents/Info.plist）: $($spec.Zip)" }
  if (-not $archOk) { throw "macOS 更新包架构与 $($spec.Arch) 不符（Mach-O cputype 不是 $($spec.Arch)）: $($spec.Zip)" }
  $leafName = Split-Path -Leaf $spec.Zip
  if ($leafName -match '(\d+\.\d+\.\d+)' -and $Matches[1] -ne $Version) {
    Write-Warning "macOS 更新包文件名含版本 $($Matches[1])，与 -Version $Version 不一致：请确认没有拿错包"
  }

  $macDir = Join-Path $OutDir $spec.Dir
  New-Item -ItemType Directory -Force -Path $macDir | Out-Null
  $macName = "x-hub-$Version-mac-$($spec.Arch).app.zip"
  $macZip = Join-Path $macDir $macName
  # 传进来的 zip 已经是 dist-release/mac-x64/<规范名>（重跑）时 Copy-Item 到自己会报错。
  # 目的路径也先 Resolve-Path：源可能是 8.3 短路径（ADMINI~1），GetFullPath 不展开它。
  $srcFull = (Resolve-Path -LiteralPath $spec.Zip).Path
  $dstFull = if (Test-Path -LiteralPath $macZip) { (Resolve-Path -LiteralPath $macZip).Path } else { [System.IO.Path]::GetFullPath($macZip) }
  if ($srcFull -ne $dstFull) {
    Copy-Item -LiteralPath $spec.Zip -Destination $macZip -Force
  }
  $macSha = (Get-FileHash -LiteralPath $macZip -Algorithm SHA256).Hash.ToLowerInvariant()
  $macSize = (Get-Item -LiteralPath $macZip).Length
  $macPlatforms[$spec.Key] = [ordered]@{
    url    = "$BaseUrl/$($spec.Dir)/$macName"
    sha256 = $macSha
    size   = $macSize
  }
  Write-Host "macOS $($spec.Arch): $macZip"
  Write-Host "  sha256 : $macSha  ($macSize bytes)"
}
if ($macPlatforms.Count -eq 0) {
  Write-Warning '未提供 macOS 更新包（-MacX64Zip / -MacArm64Zip）→ update.json 不含 mac 条目，macOS 客户端该版本显示「无更新」'
}

# ---------- update.json ----------
$platforms = [ordered]@{
  'windows-x86_64' = [ordered]@{
    url              = "$BaseUrl/win-x64/x-hub-$Version-win-x64.zip"
    portableUrl      = "$BaseUrl/win-x64/x-hub-$Version-win-x64-portable.zip"
    sha256           = $stdSha
    portableSha256   = $portableSha
    size             = $stdSize
    portableSize     = $portableSize
  }
}
foreach ($k in $macPlatforms.Keys) { $platforms[$k] = $macPlatforms[$k] }
$update = [ordered]@{
  schemaVersion      = 1
  version            = $Version
  publishedAt        = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
  minimumUpgradable  = $MinimumUpgradable
  notes              = $Notes
  platforms          = $platforms
}
$updateJson = Join-Path $OutDir 'update.json'
$update | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $updateJson -Encoding utf8

# 同时保留一处带版本号的副本（便于回溯/回滚）
$verCopy = Join-Path $pkgDir "update-$Version.json"
Copy-Item -LiteralPath $updateJson -Destination $verCopy -Force

# ---------- Ed25519 分离签名 ----------
$sigPath = "$updateJson.sig"
node (Join-Path $PSScriptRoot 'pub-sign.mjs') $SignKey $updateJson $sigPath
if ($LASTEXITCODE -ne 0) { throw 'Ed25519 签名失败' }

# ---------- 输出 ----------
Write-Host ''
Write-Host '==== 发布产物（上传到分发服务器 releases/，与 dist-release 内容对应） ====' -ForegroundColor Cyan
Write-Host "standard : $stdZip"
Write-Host "  sha256 : $stdSha  ($stdSize bytes)"
Write-Host "portable : $portableZip"
Write-Host "  sha256 : $portableSha  ($portableSize bytes)"
foreach ($k in $macPlatforms.Keys) {
  $entry = $macPlatforms[$k]
  Write-Host "$k : $($entry.url)"
  Write-Host "  sha256 : $($entry.sha256)  ($($entry.size) bytes)"
}
Write-Host "manifest : $updateJson"
Write-Host "sig      : $sigPath"
Write-Host ''
Write-Host '上传：运行 scripts\upload-release.ps1（读 XHUB_DEPLOY_* 环境变量，sftp 上传并校验）。' -ForegroundColor Yellow