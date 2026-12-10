param(
    [string]$TestExe = '.\target\debug\privacy_test.exe',
    [string]$Addr = '127.0.0.1:47820',
    [int]$Seconds = 5
)

Add-Type -Namespace PD -Name W -MemberDefinition @'
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string win);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr p);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, System.Text.StringBuilder sb, int max);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowDisplayAffinity(IntPtr h, out uint affinity);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern int GetWindowLongPtr(IntPtr h, int index);
public struct RECT { public int Left, Top, Right, Bottom; }
public delegate bool EnumProc(IntPtr h, IntPtr p);
'@

$exe = (Resolve-Path $TestExe).Path
$proc = Start-Process -FilePath $exe -ArgumentList $Addr, $Seconds -PassThru -WindowStyle Hidden

$hit = $null
$deadline = (Get-Date).AddSeconds(20)
while ((Get-Date) -lt $deadline) {
    $script:found = New-Object System.Collections.ArrayList
    $cb = [PD.W+EnumProc]{
        param($h, $l)
        $cls = New-Object System.Text.StringBuilder 256
        [void][PD.W]::GetClassName($h, $cls, 256)
        if ($cls.ToString() -eq 'PlanetDeskPrivacyShield') { [void]$script:found.Add($h) }
        return $true
    }
    [void][PD.W]::EnumWindows($cb, [IntPtr]::Zero)
    $byFind = [PD.W]::FindWindow('PlanetDeskPrivacyShield', $null)
    if ($script:found.Count -gt 0 -or $byFind -ne [IntPtr]::Zero) {
        $h = if ($script:found.Count -gt 0) { $script:found[0] } else { $byFind }
        $aff = 0
        $okAff = [PD.W]::GetWindowDisplayAffinity($h, [ref]$aff)
        $r = New-Object PD.W+RECT
        [void][PD.W]::GetWindowRect($h, [ref]$r)
        $hit = "FOUND hwnd=$h enum=$($script:found.Count) findwindow=($byFind) visible=$([PD.W]::IsWindowVisible($h)) affinity=0x{0:X} (call_ok=$okAff) rect=$($r.Left),$($r.Top)-$($r.Right),$($r.Bottom) size=$($r.Right - $r.Left)x$($r.Bottom - $r.Top)" -f $aff
        break
    }
    Start-Sleep -Milliseconds 150
}

if ($hit) { $hit } else { 'shield window never appeared' }
$proc | Wait-Process -Timeout 30
"test exit=$($proc.ExitCode)"
if (-not $hit) { exit 1 }
