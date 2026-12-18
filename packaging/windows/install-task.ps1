# Registers devcloud as a per-user logon task that restarts on failure. Usage (PowerShell, as the user that owns the Developer folder):
#   .\install-task.ps1 -Exe C:\Tools\devcloud.exe -Config C:\Users\me\devcloud\config.toml
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Config)
$a = New-ScheduledTaskAction -Execute $Exe -Argument "`"$Config`" serve"
$t = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$s = New-ScheduledTaskSettingsSet -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero) -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName DeveloperCloud -Action $a -Trigger $t -Settings $s -RunLevel Limited -Force | Out-Null
Start-ScheduledTask -TaskName DeveloperCloud
