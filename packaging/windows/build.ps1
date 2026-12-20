# Builds dist\DeveloperCloud-<version>-windows-x64.zip: DeveloperCloud.exe (tray + window, no console), devcloud.exe (CLI).
# Autostart is a per-user Run key switch in the app's Settings (no admin rights).
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..\..')
cargo build --release --locked -p devcloud-app -p devcloud
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
$v = (cargo pkgid -p devcloud-app) -replace '.*[#@]', ''
$d = "dist\DeveloperCloud-$v-windows-x64"
Remove-Item -Recurse -Force $d -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $d | Out-Null
Copy-Item target\release\devcloud-app.exe "$d\DeveloperCloud.exe"
Copy-Item target\release\devcloud.exe $d
Copy-Item LICENSE $d
Copy-Item packaging\notices\* $d
Compress-Archive -Path $d -DestinationPath "$d.zip" -Force
"built $d.zip"
