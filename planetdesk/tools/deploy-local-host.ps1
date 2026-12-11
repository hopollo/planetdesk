$ErrorActionPreference = 'Stop'
Start-Transcript "$env:TEMP\pd_deploy_log.txt" -Force
$src = 'C:\Users\HoPollo\Documents\dev\PlanetDesk\planetdesk\rust\target\release\planetdesk.exe'
Stop-Service PlanetDeskHost -Force
Get-Process planetdesk -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep 2
for ($i = 0; $i -lt 10; $i++) { try { Copy-Item $src 'C:\Program Files\PlanetDesk\planetdesk.exe' -Force; break } catch { Start-Sleep 1 } }
Copy-Item $src 'C:\Program Files\PlanetDesk\planetdesk.exe' -Force
Start-Service PlanetDeskHost
"done" | Out-File "$env:TEMP\pd_deploy_done.txt"
