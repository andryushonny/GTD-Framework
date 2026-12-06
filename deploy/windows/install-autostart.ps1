# Runs the bot at Windows startup in the background, restarting it if it ever exits.
# Run once in PowerShell *as Administrator*, from the folder with gtd.exe:
#   powershell -ExecutionPolicy Bypass -File install-autostart.ps1
# Remove: Unregister-ScheduledTask -TaskName "GTD bot" -Confirm:$false
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$exe = Join-Path $dir "gtd.exe"
$cfg = Join-Path $dir "config.yaml"
$action = New-ScheduledTaskAction -Execute $exe -Argument "--config `"$cfg`" run" -WorkingDirectory $dir
$trigger = New-ScheduledTaskTrigger -AtStartup
# S4U: runs whether you are logged on or not, with no window and no stored password.
$principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType S4U -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
Register-ScheduledTask -TaskName "GTD bot" -Action $action -Trigger $trigger -Principal $principal `
    -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName "GTD bot"
Write-Host "Installed and started. State: .\gtd.exe status"
