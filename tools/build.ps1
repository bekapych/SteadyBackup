# One-step build: Rust service and GPUI client, payload folder, MSI.
#
#   build.cmd                                  double-click or run from a console
#   powershell -ExecutionPolicy Bypass -File tools\build.ps1 [-SkipTests]
#
# Output: dist\gpui\ (client, MSI), target\msi-gpui\ (payload)
# Logs:    build-logs\<step>.log, build-logs\summary.txt
#
# The script does not install anything and does not touch the running service.
param(
    [switch]$SkipTests,
    [string]$WixBin = (Join-Path $env:TEMP 'wix314')
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$logs = Join-Path $root 'build-logs'
New-Item -ItemType Directory $logs -Force | Out-Null
if (!(Test-Path "$WixBin\candle.exe") -and (Test-Path 'C:\Tools\wix314\candle.exe')) { $WixBin = 'C:\Tools\wix314' }

$summary = New-Object System.Collections.Generic.List[string]
function Note([string]$text) {
    $summary.Add($text)
    Write-Host $text
}
function Save-Summary {
    [IO.File]::WriteAllLines((Join-Path $logs 'summary.txt'), $summary)
}
function Fail([string]$text) {
    Note "FAILED: $text"
    Save-Summary
    exit 1
}

# Runs a program with stdout and stderr written to build-logs\<name>.log. Returns the exit code.
function Step([string]$name, [string]$exe, [string]$arguments, [string]$workdir = $root) {
    $log = Join-Path $logs "$name.log"
    $out = Join-Path $logs "$name.out.tmp"
    $err = Join-Path $logs "$name.err.tmp"
    Write-Host "== ${name}: $exe $arguments"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $exe -ArgumentList $arguments -WorkingDirectory $workdir -NoNewWindow -Wait -PassThru `
        -RedirectStandardOutput $out -RedirectStandardError $err
    $code = $p.ExitCode
    $text = @()
    if (Test-Path $out) { $text += Get-Content $out; Remove-Item $out -Force }
    if (Test-Path $err) { $text += Get-Content $err; Remove-Item $err -Force }
    [IO.File]::WriteAllLines($log, [string[]]$text)
    $state = if ($code -eq 0) { 'ok' } else { "exit code $code" }
    Note ("{0,-14} {1}  ({2:n0} s)" -f $name, $state, $sw.Elapsed.TotalSeconds)
    if ($code -ne 0) {
        Write-Host "---- last lines of $log"
        $text | Select-Object -Last 40 | ForEach-Object { Write-Host $_ }
    }
    return $code
}

function Find-Tool([string]$name, [string[]]$candidates) {
    foreach ($c in $candidates) { if ($c -and (Test-Path $c)) { return $c } }
    $cmd = Get-Command $name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return $null
}

$version = '0.0.0'
$m = [regex]::Match([IO.File]::ReadAllText((Join-Path $root 'Cargo.toml')), '(?m)^version\s*=\s*"([^"]+)"')
if ($m.Success) { $version = $m.Groups[1].Value }
Note "SteadyBackup $version build, $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
Note "root: $root"

$cargo = Find-Tool 'cargo.exe' @((Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'))
if (-not $cargo) { Fail 'cargo.exe not found (Rust toolchain)' }

# ---- 1. service ---------------------------------------------------------------------------
if ($env:STEADY_TELEGRAM_API_ID -or $env:STEADY_TELEGRAM_API_HASH) {
    $api = 0
    if (![int]::TryParse($env:STEADY_TELEGRAM_API_ID, [ref]$api) -or $api -le 0 -or
        $env:STEADY_TELEGRAM_API_ID -notmatch '\A[0-9]+\z' -or
        $env:STEADY_TELEGRAM_API_HASH -notmatch '\A[0-9a-fA-F]{32}\z') {
        Fail 'Invalid Telegram application settings. Set both STEADY_TELEGRAM_API_ID and STEADY_TELEGRAM_API_HASH.'
    }
    Note 'Telegram: using build-time application credentials'
} else {
    Note 'Telegram: manual API settings (no build-time credentials)'
}
if ((Step 'rust-build' $cargo 'build --release') -ne 0) { Fail 'cargo build --release' }
if ($SkipTests) {
    Note 'rust-test      skipped (-SkipTests)'
} elseif ((Step 'rust-test' $cargo 'test --workspace') -ne 0) {
    Fail 'cargo test failed, see build-logs\rust-test.log'
}
$steady = Join-Path $root 'target\release\steady.exe'
if (-not (Test-Path $steady)) { Fail "not built: $steady" }

# ---- 2. GUI -------------------------------------------------------------------------------
$guiExe = Join-Path $root 'target\release\steady-gui.exe'
if (-not (Test-Path $guiExe)) { Fail "not built: $guiExe" }

# Keep the previous Qt distribution intact and out of the new MSI.
$dist = Join-Path $root 'dist\gpui'
New-Item -ItemType Directory $dist -Force | Out-Null
try {
    Copy-Item $guiExe (Join-Path $dist 'steady-gui.exe') -Force
} catch {
    Fail "cannot replace steady-gui.exe (is it running?): $($_.Exception.Message)"
}

Note 'gui-deploy     ok'

# ---- 4. payload ---------------------------------------------------------------------------
$payload = Join-Path $root 'target\msi-gpui'
if (Test-Path $payload) { Remove-Item $payload -Recurse -Force }
New-Item -ItemType Directory $payload | Out-Null
Copy-Item $guiExe $payload -Force
Copy-Item $steady $payload -Force
$sevenZip = Join-Path $env:ProgramFiles '7-Zip'
if ((Test-Path (Join-Path $sevenZip '7z.exe')) -and (Test-Path (Join-Path $sevenZip '7z.dll'))) {
    Copy-Item (Join-Path $sevenZip '7z.exe'), (Join-Path $sevenZip '7z.dll') $payload -Force
    Note 'payload        ok (with 7-Zip)'
} else {
    Note 'payload        ok. WARNING: 7-Zip not found in Program Files, the MSI will not contain 7z.exe.'
}

# ---- 5. MSI -------------------------------------------------------------------------------
$msi = Join-Path $dist "SteadyBackup-$version.msi"
if (-not (Test-Path (Join-Path $WixBin 'candle.exe'))) {
    Note "msi            skipped: WiX 3.14 not found in $WixBin"
    Save-Summary
    exit 2
}
$ps = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe'
$msiArgs = "-NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $root 'installer\build.ps1')`" -WixBin `"$WixBin`" -Source `"$payload`" -Out `"$msi`""
if ((Step 'msi' $ps $msiArgs) -ne 0) { Fail 'installer\build.ps1' }
if (-not (Test-Path $msi)) { Fail "MSI was not created: $msi" }

Note ''
foreach ($f in @($steady, (Join-Path $dist 'steady-gui.exe'), $msi)) {
    $i = Get-Item $f
    Note ("{0}  {1:n0} bytes  {2:yyyy-MM-dd HH:mm:ss}" -f $i.FullName, $i.Length, $i.LastWriteTime)
}
Note ("SHA256 " + (Get-FileHash $msi -Algorithm SHA256).Hash + "  " + (Split-Path $msi -Leaf))
Note 'BUILD OK'
Save-Summary
exit 0
