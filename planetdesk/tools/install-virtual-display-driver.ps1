# Installs the open-source Virtual Display Driver (MIT, VirtualDrivers).
#
# PlanetDesk's host adds a virtual monitor only when this driver is installed.
# The driver is never bundled with the app: fetch it from its own release page.
#
# Usage (elevated PowerShell):
#   .\tools\install-virtual-display-driver.ps1
#   .\tools\install-virtual-display-driver.ps1 -Version 26.12.3
#   .\tools\install-virtual-display-driver.ps1 -Uninstall
#
# The driver creates its settings at C:\VirtualDisplayDriver\vdd_settings.xml.
# The host edits that file and restarts the Root\MttVDD device, so the added
# monitor only exists while a remote session asks for it.

[CmdletBinding()]
param(
    [string]$Version = "latest",
    [switch]$Uninstall,
    [switch]$KeepDownload
)

$ErrorActionPreference = "Stop"
$repo = "VirtualDrivers/Virtual-Display-Driver"
$settingsDir = "C:\VirtualDisplayDriver"
$hardwareId = "Root\MttVDD"

function Test-Admin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-Admin)) {
    throw "Run this script from an elevated PowerShell (Run as administrator)."
}

if ($Uninstall) {
    Write-Host "Removing $hardwareId ..."
    $devices = Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
        Where-Object { $_.InstanceId -like "ROOT\MTTVDD*" }
    foreach ($device in $devices) {
        Write-Host "  removing $($device.InstanceId)"
        pnputil /remove-device $device.InstanceId | Out-Null
    }
    Write-Host "Driver packages stay in the driver store; use 'pnputil /enum-drivers' to inspect them."
    return
}

# A leftover settings file from a failed run is not enough: require the device.
$existing = Get-PnpDevice -ErrorAction SilentlyContinue |
    Where-Object { $_.HardwareID -contains $hardwareId -and $_.Status -eq "OK" }
if ($existing -and (Test-Path (Join-Path $settingsDir "vdd_settings.xml"))) {
    Write-Host "Virtual Display Driver already present at $settingsDir."
    Write-Host "The PlanetDesk host can use it. Re-run with -Uninstall to remove the device."
    exit 0
}

if ($Version -eq "latest") {
    $release = Invoke-RestMethod "https://api.github.com/repos/$repo/releases/latest"
    $Version = $release.tag_name
    $asset = $release.assets | Where-Object { $_.name -eq "VirtualDisplayDriver-x64.Driver.Only.zip" } | Select-Object -First 1
    if (-not $asset) {
        throw "Release $Version has no x64 driver-only zip."
    }
    $url = $asset.browser_download_url
} else {
    $url = "https://github.com/$repo/releases/download/$Version/VirtualDisplayDriver-x64.Driver.Only.zip"
}

$temp = Join-Path $env:TEMP ("planetdesk-vdd-" + [Guid]::NewGuid().ToString("n"))
$zip = Join-Path $temp "vdd.zip"
New-Item -ItemType Directory -Force -Path $temp | Out-Null

try {
    Write-Host "Downloading Virtual Display Driver $Version ..."
    Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
    Expand-Archive -Path $zip -DestinationPath $temp -Force

    $inf = Get-ChildItem -Path $temp -Recurse -Filter "*.inf" |
        Where-Object { $_.Name -like "*MttVDD*" } |
        Select-Object -First 1
    if (-not $inf) {
        throw "No MttVDD inf found in the downloaded package."
    }

    # The driver reads vdd_settings.xml from a fixed path at device start.
    New-Item -ItemType Directory -Force -Path $settingsDir | Out-Null
    $settings = Get-ChildItem -Path $temp -Recurse -Filter "vdd_settings.xml" | Select-Object -First 1
    if ($settings) {
        Copy-Item $settings.FullName (Join-Path $settingsDir "vdd_settings.xml") -Force
    }

    Write-Host "Installing driver package $($inf.FullName) ..."
    $result = & pnputil /add-driver $inf.FullName /install
    $result | Write-Output
    # 259 means the package was staged but no device matched yet, which is
    # expected before the root device node exists.
    if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 259) {
        throw "pnputil failed with exit code $LASTEXITCODE."
    }

    # The driver is root-enumerated: nothing creates its device node, so
    # `pnputil /install` alone leaves it unused. Create the node the way devcon
    # does, then bind the driver to it.
    $device = Get-PnpDevice -ErrorAction SilentlyContinue |
        Where-Object { $_.HardwareID -contains $hardwareId } |
        Select-Object -First 1
    if (-not $device) {
        Write-Host "Creating the $hardwareId device node ..."
        Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class VddNode {
    [StructLayout(LayoutKind.Sequential)]
    struct SP_DEVINFO_DATA { public int cbSize; public Guid ClassGuid; public int DevInst; public IntPtr Reserved; }
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid cls, IntPtr hwnd);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiCreateDeviceInfoW(IntPtr set, string name, ref Guid cls, string desc, IntPtr hwnd, int flags, ref SP_DEVINFO_DATA data);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiSetDeviceRegistryPropertyW(IntPtr set, ref SP_DEVINFO_DATA data, int prop, byte[] buf, int size);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiCallClassInstaller(int fn, IntPtr set, ref SP_DEVINFO_DATA data);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool UpdateDriverForPlugAndPlayDevicesW(IntPtr hwnd, string hwid, string inf, int flags, out bool reboot);
    public static void Create(string hwid, string inf) {
        Guid cls = new Guid("4d36e968-e325-11ce-bfc1-08002be10318");
        IntPtr set = SetupDiCreateDeviceInfoList(ref cls, IntPtr.Zero);
        var data = new SP_DEVINFO_DATA(); data.cbSize = Marshal.SizeOf(data);
        if (!SetupDiCreateDeviceInfoW(set, "Display", ref cls, null, IntPtr.Zero, 1, ref data))
            throw new System.ComponentModel.Win32Exception();
        byte[] ids = System.Text.Encoding.Unicode.GetBytes(hwid + "\0\0");
        if (!SetupDiSetDeviceRegistryPropertyW(set, ref data, 1, ids, ids.Length))
            throw new System.ComponentModel.Win32Exception();
        if (!SetupDiCallClassInstaller(0x19, set, ref data))
            throw new System.ComponentModel.Win32Exception();
        SetupDiDestroyDeviceInfoList(set);
        bool reboot;
        if (!UpdateDriverForPlugAndPlayDevicesW(IntPtr.Zero, hwid, inf, 1, out reboot))
            throw new System.ComponentModel.Win32Exception();
    }
}
"@
        [VddNode]::Create($hardwareId, $inf.FullName)
    } else {
        Write-Host "Enabling $($device.InstanceId) ..."
        Enable-PnpDevice -InstanceId $device.InstanceId -Confirm:$false
    }

    Write-Host ""
    Write-Host "Done. Check with:"
    Write-Host "  pnputil /enum-devices /class Display"
    Write-Host "  Test-Path '$settingsDir\vdd_settings.xml'"
    Write-Host ""
    Write-Host "PlanetDesk can now create a virtual monitor per session. It edits"
    Write-Host "$settingsDir\vdd_settings.xml and needs the host running elevated."
}
finally {
    if (-not $KeepDownload) {
        Remove-Item -Recurse -Force $temp -ErrorAction SilentlyContinue
    } else {
        Write-Host "Download kept at $temp"
    }
}
