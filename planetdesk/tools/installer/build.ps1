# Build planetdesk.exe and compile the Inno Setup installer.
# Usage: .\build.ps1 [-Configuration Release] [-SkipHostBuild]

param(
    [string]$Configuration = "Release",
    [switch]$SkipHostBuild
)

$ErrorActionPreference = "Stop"

$installerDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$planetdeskDir = Resolve-Path (Join-Path $installerDir "..\..")
$rustDir = Join-Path $planetdeskDir "rust"

if (-not $SkipHostBuild) {
    Write-Host "Building planetdesk ($Configuration)..."
    # Run from the workspace so rust-toolchain.toml (GNU toolchain) applies.
    # No credentials are compiled in: account config is read at runtime from
    # host-oauth.env in ProgramData\PlanetDesk or APPDATA\PlanetDesk.
    Get-ChildItem env: | Where-Object { $_.Name -like 'PD_*' -and $_.Name -ne 'PD_SIGN_THUMBPRINT' } | ForEach-Object { Remove-Item "env:$($_.Name)" }
    # Keep the builder's user-profile path out of panic messages in the exe.
    $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~"
    Push-Location $rustDir
    try { & cargo build --release -p planetdesk-host } finally { Pop-Location }
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
}

$exe = Join-Path $rustDir "target\release\planetdesk.exe"
if (-not (Test-Path $exe)) {
    throw "Missing $exe. Run without -SkipHostBuild first."
}

$iscc = Get-Command ISCC.exe -ErrorAction SilentlyContinue |
    Select-Object -First 1 -ExpandProperty Source
if (-not $iscc) {
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe"),
        # winget installs per-user by default.
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    )
    $iscc = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}
if (-not $iscc) {
    throw "ISCC.exe not found. Install Inno Setup 6 and retry."
}

Write-Host "Compiling installer with $iscc..."
& $iscc (Join-Path $installerDir "planetdesk.iss")
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE"
}

Write-Host "Installer written to $planetdeskDir\dist\installer"

$setup = Get-ChildItem (Join-Path $planetdeskDir "dist\installer") -Filter "PlanetDesk-Setup-*.exe" |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1

# Optional Authenticode signing: set PD_SIGN_THUMBPRINT to a code-signing
# certificate in the current user's store (signtool.exe from the Windows SDK).
if ($env:PD_SIGN_THUMBPRINT) {
    $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
        Where-Object FullName -like "*x64*" | Select-Object -Last 1 -ExpandProperty FullName
    if (-not $signtool) { throw "signtool.exe not found. Install the Windows SDK." }
    & $signtool sign /sha1 $env:PD_SIGN_THUMBPRINT /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $setup.FullName
    if ($LASTEXITCODE -ne 0) { throw "signtool failed with exit code $LASTEXITCODE" }
} else {
    Write-Warning "PD_SIGN_THUMBPRINT not set: installer is unsigned."
}

# Checksum last, so it matches the signed file.
$hash = (Get-FileHash $setup.FullName -Algorithm SHA256).Hash.ToLower()
"$hash  $($setup.Name)" | Set-Content -Encoding ascii -NoNewline "$($setup.FullName).sha256"
Write-Host "SHA-256 $hash"
