# Embedded in the x64 host. $Action comes exclusively from driver.rs.
$ErrorActionPreference = 'Stop'
$env:PSModulePath = "$PSHOME\Modules"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$ProgressPreference = 'SilentlyContinue'
$base = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Zhichi-Amyuni-v2'
$stateFile = Join-Path $base 'install.json'
$helper = Join-Path $base 'deviceinstaller64.exe'
$settings = 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\WUDF\Services\usbmmIdd\Parameters\Monitors'
$signer = 'Microsoft Windows Hardware Compatibility Publisher'
$infHash = 'A8750CA15A86742F3012886C9932BB974158CD2D9779CF891C730D976A47726A'
function Find-Adapter {
    $items = @(Get-CimInstance Win32_PnPSignedDriver -Filter "HardwareID='usbmmidd'")
    if ($items.Count -gt 1) { throw 'Multiple Amyuni adapters' }
    if (!$items.Count) { return }
    $d = $items[0]
    if ($d.DeviceClass -ne 'DISPLAY' -or $d.Signer -ne $signer -or
        $d.DriverVersion -ne '2.0.0.1' -or $d.InfName -notmatch '^oem\d+\.inf$' -or
        (Get-FileHash -LiteralPath "$env:SystemRoot\INF\$($d.InfName)").Hash -ne $infHash) {
        throw 'Incompatible Amyuni driver'
    }
    return $d
}
function Test-Signature($file) {
    $sig = Get-AuthenticodeSignature -LiteralPath $file
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike "CN=$signer,*") {
        throw 'Microsoft driver signature verification failed'
    }
}
function Assert-Identity($d, $record) {
    if (!$d -or $d.DeviceID -ne $record.device -or $d.InfName -ne $record.inf) {
        throw 'Driver identity has changed'
    }
}
function Restore-Slots($key, $record) {
        foreach ($slot in $record.slots) {
            if ($key.GetValue($slot.name) -ne $slot.value) { continue }
            if ($null -eq $slot.old) { $key.DeleteValue($slot.name,$false) }
            else { $key.SetValue($slot.name,[string]$slot.old) }
        }
}
function Undo-Modes($record) {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($settings,$true)
    if (!$key) { return }
    try {
        Restore-Slots $key $record
    } finally { $key.Dispose() }
}
function Remove-Adapter($d) {
    $pnputil = "$env:SystemRoot\System32\pnputil.exe"
    & $pnputil /remove-device $d.DeviceID | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Device removal failed or reboot needed' }
    # No /force or /uninstall: do not evict other consumers of this package.
    & $pnputil /delete-driver $d.InfName | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Driver package in use or restart needed' }
}
function Remove-Files {
    foreach ($leaf in 'deviceinstaller64.exe','License.txt','install.json') {
        $file = Join-Path $base $leaf
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
    }
    [IO.Directory]::Delete($base,$false)
}
function Get-Modes($key) {
    $free = @('9','1','2','3','4','6','7','0','8','5')
    $needed = @('2732,2048','2048,2732')
    foreach ($value in $needed) {
        if (@($free | Where-Object { $key.GetValue($_) -eq $value }).Count) { continue }
        $slot = $free | Where-Object { !$key.GetValue($_) } | Select-Object -First 1
        if ($null -eq $slot) {
            $slot = $free | Where-Object { $key.GetValue($_) -notin $needed -and $key.GetValue($_) -ne $key.GetValue('') } | Select-Object -First 1
        }
        if ($null -eq $slot) { throw 'No available display mode slot' }
        $free = @($free | Where-Object { $_ -ne $slot })
        [pscustomobject]@{name=$slot;old=$key.GetValue($slot);value=$value}
    }
}
function Read-Package {
    $stream = New-Object IO.MemoryStream
    [Console]::OpenStandardInput().CopyTo($stream)
    $stream.Position = 0
    if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne '629B51E9944762BAE73948171C65D09A79595CF4C771A82EBC003FBBA5B24F51') {
        throw 'Invalid Amyuni archive'
    }
    $stream.Position = 0
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipArchive]::new($stream)
    $dir = Join-Path $base ([guid]::NewGuid().ToString())
    try {
        [IO.Compression.ZipFileExtensions]::ExtractToDirectory($archive,$dir)
        $src = Join-Path $dir 'usbmmidd_v2'
        Test-Signature "$src\usbmmidd.cat"
        Test-Signature "$src\x64\usbmmIdd.dll"
        if ((Get-FileHash "$src\deviceinstaller64.exe").Hash -ne 'E9BAA02CDAE921ACF0AAE4D8E8C29A4CDF4057AB61F9C60862B7CC439E2753F7') { throw 'Invalid helper' }
        return $src
    } catch {
        if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
        throw
    } finally { $archive.Dispose() }
}
if ($Action -eq 'test-modes') {
    $key = [pscustomobject]@{data=@{'0'='1024,768';'1'='1360,768';'2'='1440,900';'3'='1600,900';'4'='1600,1200';
        '5'='1920,1080';'6'='1920,1200';'7'='2560,1440';'8'='3840,2160';''='1920,1080'}}
    $key | Add-Member ScriptMethod GetValue { param($n) $this.data[$n] }
    $key | Add-Member ScriptMethod SetValue { param($n,$v) $this.data[$n] = $v }
    $key | Add-Member ScriptMethod DeleteValue { param($n,$unused) $this.data.Remove($n) }
    $record = [pscustomobject]@{slots=@(Get-Modes $key)} | ConvertTo-Json -Depth 4 | ConvertFrom-Json
    foreach ($slot in $record.slots) { $key.SetValue($slot.name,$slot.value) }
    if ($key.GetValue('9') -ne '2732,2048' -or $key.GetValue('1') -ne '2048,2732' -or @(Get-Modes $key).Count -ne 0) { throw 'Mode installation' }
    Restore-Slots $key $record
    if ($key.GetValue('1') -ne '1360,768' -or $key.data.ContainsKey('9')) { throw 'Mode rollback' }
    $key.SetValue('1','1920,1440')
    Restore-Slots $key $record
    if ($key.GetValue('1') -ne '1920,1440') { throw 'External settings lost' }
    'passed'
    exit 0
}
if ($Action -eq 'verify') {
    $base = [IO.Path]::GetTempPath()
    $src = Read-Package
    try { Write-Output 'verified' } finally { Remove-Item -LiteralPath (Split-Path $src) -Recurse -Force }
    exit 0
}
$d = Find-Adapter
if (Test-Path -LiteralPath $stateFile) {
    $record = Get-Content -Raw -LiteralPath $stateFile | ConvertFrom-Json
    if ($d) { Assert-Identity $d $record }
}
if ($Action -eq 'status') {
    if ($record -and !$d) { 'stale' }
    elseif ($record -and $record.owned) { 'owned' }
    elseif ($record) { 'shared' }
    elseif ($d) { 'external' }
    else { 'absent' }
    exit 0
}
if ($Action -eq 'remove') {
    if (!$record) { throw 'Unmanaged adapter' }
    if ($d) {
        Undo-Modes $record
        if ($record.owned) { Remove-Adapter $d }
    }
    Remove-Files
    exit 0
}
if ($Action -ne 'install' -or $record -or (Test-Path -LiteralPath $base)) { throw 'Installation conflict' }
$owned = !$d
$null = New-Item -ItemType Directory -Path $base
try {
    $src = Read-Package
    try {
        Copy-Item -LiteralPath "$src\deviceinstaller64.exe","$src\License.txt" -Destination $base
        if ($owned) {
            Push-Location $src
            try { & $helper install usbmmIdd.inf usbmmidd | Out-Null } finally { Pop-Location }
            for ($i=0; $i -lt 15 -and !$d; $i++) {
                Start-Sleep -Milliseconds 500
                $d = Find-Adapter
            }
            if (!$d) { throw 'Adapter installation failed' }
        }
    } finally { Remove-Item -LiteralPath (Split-Path $src) -Recurse -Force }
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($settings,$true)
    if (!$key) { throw 'Missing Amyuni monitor settings' }
    try {
        $record = [pscustomobject]@{owned=$owned;device=$d.DeviceID;inf=$d.InfName;slots=@(Get-Modes $key)}
        $record | ConvertTo-Json -Depth 4 | Set-Content -Encoding UTF8 -LiteralPath $stateFile
        foreach ($slot in $record.slots) { $key.SetValue($slot.name,$slot.value) }
    } finally { $key.Dispose() }
} catch {
    if ($record) { Undo-Modes $record }
    if ($owned -and $d) { Remove-Adapter $d }
    Remove-Files
    throw
}
exit 0
