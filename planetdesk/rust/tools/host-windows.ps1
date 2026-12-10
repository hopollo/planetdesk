Add-Type -Namespace PD -Name Enum -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr p);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, System.Text.StringBuilder sb, int max);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, System.Text.StringBuilder sb, int max);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowDisplayAffinity(IntPtr h, out uint affinity);
public delegate bool EnumProc(IntPtr h, IntPtr p);
'@

$procs = @(Get-Process planetdesk-host -ErrorAction SilentlyContinue)
if ($procs.Count -eq 0) { "no host process"; exit 1 }
$script:pids = @($procs | ForEach-Object { [uint32]$_.Id })
$script:lines = New-Object System.Collections.ArrayList

$cb = [PD.Enum+EnumProc]{
    param($h, $l)
    $owner = 0
    [void][PD.Enum]::GetWindowThreadProcessId($h, [ref]$owner)
    if ($script:pids -contains $owner) {
        $cls = New-Object System.Text.StringBuilder 256
        [void][PD.Enum]::GetClassName($h, $cls, 256)
        $txt = New-Object System.Text.StringBuilder 256
        [void][PD.Enum]::GetWindowText($h, $txt, 256)
        $aff = 0
        [void][PD.Enum]::GetWindowDisplayAffinity($h, [ref]$aff)
        $line = "pid=$owner hwnd=$h class='$($cls.ToString())' title='$($txt.ToString())' visible=$([PD.Enum]::IsWindowVisible($h)) affinity=0x{0:X}" -f $aff
        [void]$script:lines.Add($line)
    }
    return $true
}
[void][PD.Enum]::EnumWindows($cb, [IntPtr]::Zero)
$script:lines | ForEach-Object { $_ }
"windows=$($script:lines.Count)"
