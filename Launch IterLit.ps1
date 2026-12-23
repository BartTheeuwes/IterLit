$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path

# Portable release layout puts iterlit.exe in the root folder; source checkouts use target\release\iterlit.exe
$PortableExe = Join-Path $Root "iterlit.exe"
$CargoExe = Join-Path $Root "target\release\iterlit.exe"

if (Test-Path $PortableExe) {
    $Exe = $PortableExe
} elseif (Test-Path $CargoExe) {
    $Exe = $CargoExe
} else {
    Write-Host "Release binary not found; building IterLit..."
    Push-Location $Root
    cargo build --release --workspace
    Pop-Location
    $Exe = $CargoExe
}

Start-Process -FilePath $Exe -WorkingDirectory $Root
