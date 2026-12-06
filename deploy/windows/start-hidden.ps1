# Starts gtd.exe in the background (no window). Keep this script next to gtd.exe.
# Usage: right-click > Run with PowerShell, or: powershell -ExecutionPolicy Bypass -File start-hidden.ps1
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
Start-Process -FilePath (Join-Path $dir "gtd.exe") `
    -ArgumentList @("--config", "`"$(Join-Path $dir 'config.yaml')`"", "run") `
    -WorkingDirectory $dir -WindowStyle Hidden
Write-Host "GTD bot started in the background. State: .\gtd.exe status"
