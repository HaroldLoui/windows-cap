# 构建 MSI 安装包（WiX 3，按用户安装，不弹 UAC）
param(
    [switch]$NoBuild,
    [string]$Exe = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$versionLine = Select-String -Path 'Cargo.toml' -Pattern '^version = "(.+)"$'
$version = $versionLine.Matches[0].Groups[1].Value

if ([string]::IsNullOrWhiteSpace($Exe)) {
    $Exe = Join-Path $root 'target\release\window-cap.exe'
}
if (-not (Test-Path $Exe)) {
    throw "未找到 $Exe；请先执行 cargo build --release"
}

if (-not $NoBuild) {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release 失败" }
}

# 步骤 1：准备 WiX 3 二进制（首次运行下载到 target/wix）。
$wixBin = Join-Path $root 'target\wix\bin'
$candle = Join-Path $wixBin 'candle.exe'
$light = Join-Path $wixBin 'light.exe'
if (-not (Test-Path $candle) -or -not (Test-Path $light)) {
    $zip = Join-Path $root 'target\wix\wix314-binaries.zip'
    New-Item -ItemType Directory -Force -Path (Split-Path $zip) | Out-Null
    if (-not (Test-Path $zip)) {
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest -Uri 'https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip' -OutFile $zip
    }
    Expand-Archive -Path $zip -DestinationPath $wixBin -Force
}

# 步骤 2：编译 WiX 源并链接 MSI。
$obj = Join-Path $root 'target\wix\window-cap.wixobj'
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$msi = Join-Path $dist "window-cap-$version.msi"

& $candle -nologo -arch x64 `
    "-dVersion=$version" `
    "-dSourceDir=$root" `
    "-dReleaseExe=$Exe" `
    "-dLicenseRtf=$root\packaging\License.rtf" `
    -out $obj `
    (Join-Path $root 'packaging\window-cap.wxs')
if ($LASTEXITCODE -ne 0) { throw "candle 失败（exit $LASTEXITCODE）" }

$linked = $false
foreach ($culture in @('zh-CN', 'en-us')) {
    if (Test-Path $msi) { Remove-Item $msi -Force }
    & $light -nologo -ext WixUIExtension "-cultures:$culture" -out $msi $obj
    if ($LASTEXITCODE -eq 0 -and (Test-Path $msi)) {
        $linked = $true
        break
    }
}
if (-not $linked) { throw 'light 链接 MSI 失败' }

$size = (Get-Item $msi).Length
Write-Host "MSI 打包完成: $msi（$size 字节）"
