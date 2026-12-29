$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

Write-Host "=== Building Cliply (Windows x64 release, bundled SQLite) ==="
cargo build --release --locked

$Bin = Join-Path $Root "target\release\cliply.exe"
$Dist = Join-Path $Root "dist"
$Zip = Join-Path $Dist "Cliply-windows-x64.zip"

New-Item -ItemType Directory -Force -Path $Dist | Out-Null
if (Test-Path $Zip) { Remove-Item -Force $Zip }

Compress-Archive -Path $Bin, (Join-Path $Root "LICENSE"), (Join-Path $Root "README.md") -DestinationPath $Zip
Write-Host "Packaged: $Bin"
Write-Host "Packaged: $Zip"
