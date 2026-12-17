# Builds the SWftp release and debug exes, and the installer into dist\.
#   powershell -ExecutionPolicy Bypass -File installer\build.ps1
#   ... -SkipDebug    leaves out the debug exe (the GitHub release builds use this)
# Needs Rust plus Inno Setup 6 (winget install JRSoftware.InnoSetup).

param([switch]$SkipDebug)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "SWftp $version"

# Refresh the dependency license notices first: they are embedded in the exe (Help > About).
cargo run --release --locked --quiet --example third_party_notices -- THIRD-PARTY-NOTICES.txt
if ($LASTEXITCODE -ne 0) { throw "writing THIRD-PARTY-NOTICES.txt failed" }
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
# The debug exe too (target\debug\swftp.exe): it runs with a console window that shows panic messages, for testing.
if (-not $SkipDebug) {
    cargo build --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build (debug) failed" }
    Write-Host "Built target\release\swftp.exe and target\debug\swftp.exe"
}
cargo run --locked --quiet --example write_icon -- installer\swftp.ico
if ($LASTEXITCODE -ne 0) { throw "writing the icon failed" }
New-Item -ItemType Directory -Force dist | Out-Null

$iscc = @(
    (Get-Command iscc -ErrorAction SilentlyContinue).Source,
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if ($iscc) {
    & $iscc /Q "/DAppVersion=$version" installer\swftp.iss
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }
    Write-Host "Built dist\SWftp-$version-x64.exe"
} else {
    Write-Warning "Inno Setup not found; skipping the .exe installer"
    if ($env:CI) { throw "Inno Setup is required on the build server" }
}
