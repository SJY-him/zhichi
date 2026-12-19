param(
    [string]$SshHost = "127.0.0.1",
    [int]$SshPort = 2222,
    [string]$SshUser = "sjy",
    [switch]$Clean
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$ipadSrcDir = Join-Path $repoRoot "clients\ipad"
$distDir = Join-Path $repoRoot "dist"
$outputIpa = Join-Path $distDir "Zhichi-iPadOS.ipa"
$remoteTarget = "$SshUser@$SshHost"
$tmpTar = Join-Path $env:TEMP ("zhichi-ipad-src-" + [guid]::NewGuid().ToString("N") + ".tar.gz")

if (-not (Test-Path (Join-Path $ipadSrcDir "project.yml"))) {
    throw "未找到 $ipadSrcDir\project.yml"
}

$sw = [System.Diagnostics.Stopwatch]::StartNew()

Write-Host "[1/4] 检查 macOS 虚拟机 SSH 连通性 ($remoteTarget`:$SshPort)..." -ForegroundColor Cyan
ssh -o BatchMode=yes -o ConnectTimeout=5 -p $SshPort $remoteTarget "true" 2>$null
if ($LASTEXITCODE -ne 0) {
    throw "无法免密连接 macOS 虚拟机 ($remoteTarget`:$SshPort)。请确认 Reims-Go 虚拟机已开机、已开启 SSH 端口转发，且 macOS 已开启「远程登录」。"
}

try {
    Write-Host "[2/4] 打包并同步 clients/ipad 源码到虚拟机..." -ForegroundColor Cyan
    tar -C (Join-Path $repoRoot "clients") --exclude="ipad/build" --exclude="ipad/Zhichi.xcodeproj" -czf $tmpTar ipad
    if ($LASTEXITCODE -ne 0) { throw "打包源码失败" }

    ssh -o BatchMode=yes -p $SshPort $remoteTarget "mkdir -p ~/work/zhichi/clients"
    scp -o BatchMode=yes -q -P $SshPort $tmpTar "${remoteTarget}:~/work/ipad-src.tar.gz"
    if ($LASTEXITCODE -ne 0) { throw "上传源码失败" }

    Write-Host "[3/4] 在虚拟机内执行 XcodeGen 与 xcodebuild..." -ForegroundColor Cyan
    $cleanArg = if ($Clean) { "clean build" } else { "build" }
    $remoteScript = @"

set -e
mkdir -p ~/work/zhichi/clients/ipad
find ~/work/zhichi/clients/ipad -mindepth 1 -maxdepth 1 ! -name build -exec rm -rf {} +
tar -C ~/work/zhichi/clients -xzf ~/work/ipad-src.tar.gz
cd ~/work/zhichi/clients/ipad
XCODEGEN_BIN="`$HOME/tools/xcodegen/xcodegen/bin/xcodegen"
if [ ! -x "`$XCODEGEN_BIN" ]; then
  XCODEGEN_BIN="`$(command -v xcodegen || true)"
fi
if [ -z "`$XCODEGEN_BIN" ]; then
  echo "未找到 xcodegen，请先安装" >&2
  exit 1
fi
"`$XCODEGEN_BIN" generate
xcodebuild -project Zhichi.xcodeproj -scheme Zhichi -sdk iphoneos -configuration Release -derivedDataPath build/DerivedData CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY= $cleanArg
mkdir -p build/ipa/Payload
rm -rf build/ipa/Payload/Zhichi.app build/ipa/Zhichi-iPadOS.ipa
cp -r build/DerivedData/Build/Products/Release-iphoneos/Zhichi.app build/ipa/Payload/
cd build/ipa
zip -qr Zhichi-iPadOS.ipa Payload
"@ -replace "`r`n", "`n"

    $remoteScript | ssh -o BatchMode=yes -p $SshPort $remoteTarget "tr -d '\r' | bash -s"
    if ($LASTEXITCODE -ne 0) { throw "虚拟机内编译失败，请查看上方 xcodebuild 输出" }

    Write-Host "[4/4] 拉回成品 IPA 到 Windows..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    scp -o BatchMode=yes -q -P $SshPort "${remoteTarget}:~/work/zhichi/clients/ipad/build/ipa/Zhichi-iPadOS.ipa" $outputIpa
    if ($LASTEXITCODE -ne 0) { throw "拉回 IPA 失败" }
}
finally {
    Remove-Item -Force -ErrorAction SilentlyContinue $tmpTar
}

$sw.Stop()
$item = Get-Item $outputIpa
$sizeMB = [math]::Round($item.Length / 1MB, 2)
Write-Host ""
Write-Host "打包完成: $outputIpa ($sizeMB MB)，耗时 $([math]::Round($sw.Elapsed.TotalSeconds, 1)) 秒" -ForegroundColor Green
