$ErrorActionPreference = "Stop"

# Strict zero C: drive footprint — reuse existing D:\rustdesk-dev toolchains
$env:RUSTUP_HOME = "D:\rustdesk-dev\rustup"
$env:CARGO_HOME = "D:\rustdesk-dev\cargo"
$env:PATH = "D:\rustdesk-dev\cargo\bin;$env:PATH"

$vsDevCmd = "D:\rustdesk-dev\VS2022BuildTools\Common7\Tools\VsDevCmd.bat"
if (Test-Path $vsDevCmd) {
    Write-Host "=== Loading VS 2022 x64 MSVC environment ==="
    $envDump = cmd /c "`"$vsDevCmd`" -arch=x64 -host_arch=x64 -no_logo && set"
    foreach ($line in $envDump) {
        if ($line -match "^([^=]+)=(.*)$") {
            [System.Environment]::SetEnvironmentVariable($matches[1], $matches[2], "Process")
        }
    }
}

Push-Location "D:\zhichi\host"
try {
    Write-Host "=== Running Rust unit tests ==="
    cargo test --offline
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }

    Write-Host "=== Building zhichi-host-win (release) ==="
    cargo build --release --offline -p zhichi-host-win
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    Write-Host "=== Building zhichi-vcam (x64) ==="
    $vcamDir = Join-Path $PWD "target\release"
    New-Item -ItemType Directory -Force -Path $vcamDir | Out-Null
    cl.exe /nologo /std:c++17 /utf-8 /O2 /MT /EHsc /W4 /LD /Fo"$vcamDir\vcam.obj" zhichi-vcam\vcam.cpp `
        /link /DEF:zhichi-vcam\vcam.def /OUT:"$vcamDir\zhichi-vcam.dll" /IMPLIB:"$vcamDir\zhichi-vcam.lib" `
        mfplat.lib mfuuid.lib ole32.lib advapi32.lib user32.lib
    if ($LASTEXITCODE -ne 0) { throw "zhichi-vcam build failed" }

    $distDir = "D:\zhichi\dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    Copy-Item "$vcamDir\zhichi-vcam.dll" "$distDir\zhichi-vcam.dll" -Force
    Copy-Item "D:\zhichi\host\target\release\zhichi-host-win.exe" "$distDir\zhichi-host-win.exe" -Force
    Write-Host "=== BUILD SUCCEEDED: $distDir\zhichi-host-win.exe ==="
} finally {
    Pop-Location
}
