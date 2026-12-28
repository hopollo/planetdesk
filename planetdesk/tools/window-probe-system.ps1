param([Parameter(Mandatory)][string]$Window)
# Runs --window-probe as SYSTEM in the console session, like the installed host.
# Report and picture: C:\ProgramData\PlanetDesk\window-probe.*
# Needs an elevated shell. The task it makes is removed again.
$dir = Join-Path $env:ProgramData 'PlanetDesk'
$log = "$dir\window-probe.log"
$target = Join-Path $PSScriptRoot '..\rust\target\debug' | Resolve-Path
$name = 'PlanetDeskWindowProbe'
"probe $(Get-Date)" | Set-Content $log
function Wait-Report($path) {
    for ($i = 0; $i -lt 24 -and -not (Test-Path $path); $i++) { Start-Sleep -Milliseconds 500 }
    Test-Path $path
}
$out = "$dir\window-probe"
Remove-Item "$out.txt", "$out.png", "$out.cmd", "$out.out" -ErrorAction SilentlyContinue
# A .cmd file keeps the quoting simple and catches the helper's errors.
# SYSTEM has no MinGW on its PATH, so borrow the installed host's DLLs.
"@set `"PATH=$env:ProgramFiles\PlanetDesk;%PATH%`"`r`n@`"$target\examples\as_service_child.exe`" `"$target\planetdesk.exe`" --window-probe $Window 3 --out `"$out`" > `"$out.out`" 2>&1" |
    Set-Content "$out.cmd" -Encoding Ascii
try {
    $action = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument "/c `"$out.cmd`""
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries
    Register-ScheduledTask $name -Action $action -Settings $settings -User 'SYSTEM' -RunLevel Highest -Force -ErrorAction Stop | Out-Null
    Start-ScheduledTask $name -ErrorAction Stop
    "task report=$(Wait-Report "$out.txt") result=$((Get-ScheduledTaskInfo $name).LastTaskResult)" | Add-Content $log
} catch { "task error: $_" | Add-Content $log }
Unregister-ScheduledTask $name -Confirm:$false -ErrorAction SilentlyContinue
Get-Content "$out.out", "$out.txt" -ErrorAction SilentlyContinue | Add-Content $log
Remove-Item "$out.cmd" -ErrorAction SilentlyContinue
