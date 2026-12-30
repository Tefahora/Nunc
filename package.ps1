# Makes in target\package what a version puts online: the program with its notices, their sum, and the installer.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
cargo run --locked --example licenses
if ($LASTEXITCODE -ne 0) { throw 'The notices of the libraries failed' }

$out = 'target\package'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory $out | Out-Null
$zip = "$out\nunc-windows-x64.zip"
Compress-Archive target\release\nunc.exe, LICENSE, THIRD-PARTY.txt, target\LIBRARIES.txt $zip
$sum = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Set-Content "$zip.sha256" "$sum  nunc-windows-x64.zip" -Encoding Ascii
Copy-Item install.ps1 $out
Get-ChildItem $out | ForEach-Object { "$($_.Name) $($_.Length)" }
