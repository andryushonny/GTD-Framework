# Stops the background bot. Data is safe: every saved item is already on disk (SQLite WAL).
Stop-ScheduledTask -TaskName "GTD bot" -ErrorAction SilentlyContinue
Get-Process gtd -ErrorAction SilentlyContinue | Stop-Process
Write-Host "Stopped."
