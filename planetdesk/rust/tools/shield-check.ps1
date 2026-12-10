Add-Type -Namespace PD -Name Shield -MemberDefinition @'
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string win);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowDisplayAffinity(IntPtr h, out uint affinity);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
public struct RECT { public int Left, Top, Right, Bottom; }
'@

for ($i = 0; $i -lt 60; $i++) {
    $h = [PD.Shield]::FindWindow('PlanetDeskPrivacyShield', $null)
    if ($h -ne [IntPtr]::Zero) {
        $aff = 0
        $ok = [PD.Shield]::GetWindowDisplayAffinity($h, [ref]$aff)
        $r = New-Object PD.Shield+RECT
        [void][PD.Shield]::GetWindowRect($h, [ref]$r)
        $vis = [PD.Shield]::IsWindowVisible($h)
        "SHIELD hwnd=$h visible=$vis affinity=0x{0:X} (ok=$ok) rect=$($r.Left),$($r.Top)-$($r.Right),$($r.Bottom) size=$($r.Right - $r.Left)x$($r.Bottom - $r.Top)" -f $aff
        exit 0
    }
    Start-Sleep -Milliseconds 200
}
"SHIELD not found within 12s"
exit 1
