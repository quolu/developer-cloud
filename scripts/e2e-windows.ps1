# Windows e2e: real Core + WindowsGate (Cloud Filter) on a temp Developer root. Run from repo root: powershell -ExecutionPolicy Bypass -File scripts\e2e-windows.ps1
$ErrorActionPreference = 'Continue'
cargo build -q -p devcloud
$exe = (Resolve-Path target\debug\devcloud.exe).Path
$t = Join-Path $env:TEMP "dc-e2e-$(Get-Random)"; $dev = "$t\Developer"; $share = "$t\share"; $state = "$t\state"
New-Item -ItemType Directory "$dev\p\sub","$dev\p\.git","$share","$state" | Out-Null
"hello" | Set-Content "$dev\p\sub\a.txt"
@("developer_root = '$dev'","remote_root = '$share'","state_dir = '$state'","idle_secs = 0") | Set-Content "$t\config.toml"
$env:DEVCLOUD_TRACE = "1"
$p = Start-Process $exe -ArgumentList "$t\config.toml","serve","--evict-now","p" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$t\out.log" -RedirectStandardError "$t\err.log"
for ($i=0; $i -lt 100 -and -not ((Get-Content "$t\out.log" -ErrorAction SilentlyContinue) -match 'ready'); $i++) { Start-Sleep -Milliseconds 200 }
"[0] " + ((Get-Content "$t\out.log") -join ' ') + " | share: " + ((Get-ChildItem $share).Name -join ' ') + " | attrs: " + (Get-Item "$dev\p" -Force).Attributes
$x = @(Get-ChildItem $dev -Force); "[1] parent listing ok, staging exists: " + (Test-Path "$dev\.devcloud-staging\p.tmp") + " (expect False)"
$y = @(Get-ChildItem "$dev\p" -Recurse -Force); "[1b] recursive listing: $($y.Count) entries, staging exists: " + (Test-Path "$dev\.devcloud-staging\p.tmp") + " (expect False)"
$s = Get-Date; $c = Get-Content "$dev\p\sub\a.txt"; "[2] read '$c' after {0:N1}s" -f ((Get-Date)-$s).TotalSeconds
Start-Sleep 1
"[3] attrs after: " + (Get-Item "$dev\p" -Force).Attributes + " | .git: " + (Test-Path "$dev\p\.git")
"[4] state: " + ((& $exe "$t\config.toml" status) -join ' ')
"=== stderr ==="; Get-Content "$t\err.log"
Stop-Process $p -Force; Start-Sleep 1; & $exe "$t\config.toml" unregister
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
