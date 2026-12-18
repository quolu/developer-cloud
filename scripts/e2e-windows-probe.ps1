# Which parent-level operations trigger a restore of an evicted project? Fresh daemon + eviction per operation.
$ErrorActionPreference = 'Continue'
$exe = (Resolve-Path target\debug\devcloud.exe).Path
function one($name, $sb) {
  $t = Join-Path $env:TEMP "dc-probe-$(Get-Random)"; $dev = "$t\Developer"
  New-Item -ItemType Directory "$dev\p\sub","$t\share","$t\state" | Out-Null; "hello" | Set-Content "$dev\p\sub\a.txt"
  @("developer_root = '$dev'","remote_root = '$t\share'","state_dir = '$t\state'","idle_secs = 0") | Set-Content "$t\config.toml"
  $env:DEVCLOUD_TRACE = "1"
  $p = Start-Process $exe -ArgumentList "$t\config.toml","serve","--evict-now","p" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$t\out.log" -RedirectStandardError "$t\err.log"
  for ($i=0; $i -lt 100 -and -not ((Get-Content "$t\out.log" -ErrorAction SilentlyContinue) -match 'ready'); $i++) { Start-Sleep -Milliseconds 200 }
  $global:dev = $dev; & $sb | Out-Null; Start-Sleep -Milliseconds 600
  $hit = @(Get-Content "$t\err.log" -ErrorAction SilentlyContinue | Where-Object { $_ -match 'path=.*\\p ' })
  "{0,-34} restore triggered: {1} {2}" -f $name, ($hit.Count -gt 0), ($hit | ForEach-Object { ($_ -split 'image=')[1] -replace '.*\\','' })
  Stop-Process $p -Force; Start-Sleep 1; & $exe "$t\config.toml" unregister
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
one 'Get-Item p (attrs)'            { Get-Item "$global:dev\p" -Force }
one 'cmd dir parent'                { cmd /c "dir $global:dev" }
one 'Test-Path p'                   { Test-Path "$global:dev\p" }
one 'Get-ChildItem parent'          { Get-ChildItem $global:dev }
one 'Get-ChildItem parent -Force'   { Get-ChildItem $global:dev -Force }
one '.NET EnumerateDirectories'     { [IO.Directory]::EnumerateDirectories($global:dev) | Out-Null }
one 'cmd dir p (child access)'      { cmd /c "dir $global:dev\p" }
