param(
    [string]$SshHost = "127.0.0.1",
    [int]$SshPort = 2222,
    [string]$SshUser = "sjy",
    [switch]$Clean
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$macSrcDir = Join-Path $repoRoot "host\zhichi-host-macos-app"
$distDir = Join-Path $repoRoot "dist"
$outputZip = Join-Path $distDir "Zhichi-macOS-Host-arm64.zip"
$outputCer = Join-Path $distDir "Zhichi-Mac-Signing.cer"
$remoteTarget = "$SshUser@$SshHost"
$tmpTar = Join-Path $env:TEMP ("zhichi-macos-host-src-" + [guid]::NewGuid().ToString("N") + ".tar.gz")

if (-not (Test-Path (Join-Path $macSrcDir "project.yml"))) {
    throw "未找到 $macSrcDir\project.yml"
}

$sw = [System.Diagnostics.Stopwatch]::StartNew()

Write-Host "[1/4] 检查 macOS 虚拟机 SSH 连通性 ($remoteTarget`:$SshPort)..." -ForegroundColor Cyan
ssh -o BatchMode=yes -o ConnectTimeout=5 -p $SshPort $remoteTarget "true" 2>$null
if ($LASTEXITCODE -ne 0) {
    throw "无法免密连接 macOS 虚拟机 ($remoteTarget`:$SshPort)。请确认 macOS 虚拟机已开机、已开启 SSH 端口转发，且 macOS 已开启「远程登录」。"
}

try {
    Write-Host "[2/4] 打包并同步 host/zhichi-host-macos-app 源码到虚拟机..." -ForegroundColor Cyan
    tar -C (Join-Path $repoRoot "host") --exclude="zhichi-host-macos-app/build" --exclude="zhichi-host-macos-app/ZhichiHostMac.xcodeproj" -czf $tmpTar zhichi-host-macos-app
    if ($LASTEXITCODE -ne 0) { throw "打包源码失败" }

    ssh -o BatchMode=yes -p $SshPort $remoteTarget "mkdir -p ~/work/zhichi/host"
    scp -o BatchMode=yes -q -P $SshPort $tmpTar "${remoteTarget}:~/work/macos-host-src.tar.gz"
    if ($LASTEXITCODE -ne 0) { throw "上传源码失败" }

    Write-Host "[3/4] 在虚拟机内执行 XcodeGen 与 xcodebuild (Apple Silicon arm64)..." -ForegroundColor Cyan
    $cleanArg = if ($Clean) { "clean build" } else { "build" }
    $remoteScript = @"

set -e
mkdir -p ~/work/zhichi/host/zhichi-host-macos-app
find ~/work/zhichi/host/zhichi-host-macos-app -mindepth 1 -maxdepth 1 ! -name build -exec rm -rf {} +
tar -C ~/work/zhichi/host -xzf ~/work/macos-host-src.tar.gz
cd ~/work/zhichi/host/zhichi-host-macos-app
XCODEGEN_BIN="`$HOME/tools/xcodegen/xcodegen/bin/xcodegen"
if [ ! -x "`$XCODEGEN_BIN" ]; then
  XCODEGEN_BIN="`$(command -v xcodegen || true)"
fi
if [ -z "`$XCODEGEN_BIN" ]; then
  echo "未找到 xcodegen，请先安装" >&2
  exit 1
fi
"`$XCODEGEN_BIN" generate
xcodebuild -project ZhichiHostMac.xcodeproj -scheme ZhichiHostMac -sdk macosx -configuration Release -derivedDataPath build/DerivedData ARCHS=arm64 ONLY_ACTIVE_ARCH=NO CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY= $cleanArg
APP_PATH="build/DerivedData/Build/Products/Release/ZhichiHostMac.app"
if [ ! -d "`$APP_PATH" ]; then
  echo "未找到编译产物 `$APP_PATH" >&2
  exit 1
fi
CERT_NAME="Zhichi Mac Host Signing"
KC="`$HOME/Library/Keychains/zhichi-signing.keychain-db"
CERT_DIR="`$HOME/work/zhichi-signing"
mkdir -p "`$CERT_DIR"
if ! security find-identity -p codesigning "`$KC" 2>/dev/null | grep -q "`$CERT_NAME"; then
  rm -f "`$KC"
  security create-keychain -p "zhichi-local-sign" "`$KC"
  security set-keychain-settings "`$KC"
  security unlock-keychain -p "zhichi-local-sign" "`$KC"
  cat > "`$CERT_DIR/cert.cnf" << 'CERTEOF'
[ req ]
default_bits       = 2048
distinguished_name = req_dn
x509_extensions    = v3_cs
prompt             = no

[ req_dn ]
CN = Zhichi Mac Host Signing
O  = Zhichi

[ v3_cs ]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
CERTEOF
  openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -config "`$CERT_DIR/cert.cnf" \
    -keyout "`$CERT_DIR/signing.key" \
    -out "`$CERT_DIR/signing.pem"
  openssl x509 -in "`$CERT_DIR/signing.pem" -outform DER -out "`$CERT_DIR/Zhichi-Mac-Signing.cer"
  openssl pkcs12 -export -legacy \
    -inkey "`$CERT_DIR/signing.key" \
    -in "`$CERT_DIR/signing.pem" \
    -passout pass:zhichi-p12 \
    -out "`$CERT_DIR/signing.p12" 2>/dev/null || \
  openssl pkcs12 -export \
    -inkey "`$CERT_DIR/signing.key" \
    -in "`$CERT_DIR/signing.pem" \
    -passout pass:zhichi-p12 \
    -out "`$CERT_DIR/signing.p12"
  security import "`$CERT_DIR/signing.p12" -k "`$KC" -P "zhichi-p12" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "zhichi-local-sign" "`$KC" >/dev/null
fi
security unlock-keychain -p "zhichi-local-sign" "`$KC"
EXISTING_KCS="`$(security list-keychains -d user | tr -d '"' | tr '\n' ' ')"
security list-keychains -d user -s "`$KC" `$EXISTING_KCS
CERT_SHA1="`$(security find-identity -p codesigning "`$KC" | grep "`$CERT_NAME" | head -n 1 | awk '{print `$2}')"
if [ -z "`$CERT_SHA1" ]; then
  echo "未找到固定签名证书指纹" >&2
  exit 1
fi
codesign --force --deep --keychain "`$KC" --sign "`$CERT_NAME" \
  -r="designated => identifier \"com.zhichi.host.macos\" and certificate leaf = H\"`$CERT_SHA1\"" \
  "`$APP_PATH"
codesign -dv -r - "`$APP_PATH" 2>&1 | head -n 10
mkdir -p build/out
rm -rf build/out/ZhichiHostMac.app build/out/Zhichi-macOS-Host-arm64.zip
cp -R "`$APP_PATH" build/out/
cd build/out
ditto -c -k --sequesterRsrc --keepParent ZhichiHostMac.app Zhichi-macOS-Host-arm64.zip
"@ -replace "`r`n", "`n"

    $remoteScript | ssh -o BatchMode=yes -p $SshPort $remoteTarget "tr -d '\r' | bash -s"
    if ($LASTEXITCODE -ne 0) { throw "虚拟机内编译失败，请查看上方 xcodebuild 输出" }

    Write-Host "[4/4] 拉回成品 macOS 被控端与公钥证书到 Windows..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    scp -o BatchMode=yes -q -P $SshPort "${remoteTarget}:~/work/zhichi/host/zhichi-host-macos-app/build/out/Zhichi-macOS-Host-arm64.zip" $outputZip
    if ($LASTEXITCODE -ne 0) { throw "拉回 ZIP 失败" }
    scp -o BatchMode=yes -q -P $SshPort "${remoteTarget}:~/work/zhichi-signing/Zhichi-Mac-Signing.cer" $outputCer
    if ($LASTEXITCODE -ne 0) { throw "拉回公钥证书失败" }
}
finally {
    Remove-Item -Force -ErrorAction SilentlyContinue $tmpTar
}

$sw.Stop()
$item = Get-Item $outputZip
$sizeMB = [math]::Round($item.Length / 1MB, 2)
Write-Host ""
Write-Host "打包完成: $outputZip ($sizeMB MB)，耗时 $([math]::Round($sw.Elapsed.TotalSeconds, 1)) 秒" -ForegroundColor Green
