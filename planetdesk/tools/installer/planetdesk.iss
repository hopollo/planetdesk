; PlanetDesk host installer (Inno Setup 6).
;
; Build the app first:
;   cargo build --release -p planetdesk-host
; then compile this script with ISCC (see README.md).
;
; The installer copies the single PlanetDesk exe (controller + host body),
; registers the PlanetDeskHost LocalSystem service, opens QUIC/WebTransport UDP
; ports in Windows Firewall, and removes all of it again on uninstall.

#define MyAppName "PlanetDesk"
#define MyAppExeName "planetdesk.exe"
#define MySetupName "PlanetDesk-Setup.exe"
#define MyAppVersion "0.1.21"
#define MyAppPublisher "PlanetDesk"
#define ServiceName "PlanetDeskHost"
#define FirewallRuleQuic "PlanetDesk Host (QUIC 47820)"
#define FirewallRuleWebTransport "PlanetDesk Host (WebTransport 47822)"
#define FirewallRuleDiscovery "PlanetDesk Host (Discovery 47821)"
#define FirewallRuleApp "PlanetDesk"

[Setup]
SetupIconFile=..\..\rust\crates\host\assets\planetdesk.ico
; Never reuse another app's AppId: this one owns the uninstall entry.
AppId={{6C4C1E2A-7F2B-4A4D-9B73-3F0C7A5D9E11}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\PlanetDesk
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputDir=..\..\dist\installer
OutputBaseFilename=PlanetDesk-Setup-{#MyAppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayName={#MyAppName} {#MyAppVersion}
UninstallDisplayIcon={app}\{#MyAppExeName}
SetupLogging=yes
CloseApplications=yes
RestartApplications=no
; A running host or service must be stopped before the exe can be replaced.
RestartIfNeededByRun=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\rust\target\release\planetdesk.exe"; DestDir: "{app}"; Flags: ignoreversion
; Cache this very setup next to the app, so either PC can hand its own version
; to the other one for a peer-to-peer update. When Setup is already running
; from that cached copy, the check below skips the copy-onto-itself.
Source: "{srcexe}"; DestDir: "{app}\setup"; DestName: "{#MySetupName}"; \
  Flags: external ignoreversion; Check: CacheSetup
; Google desktop sign-in client and Firebase web config. Installed-app OAuth
; clients are public by design (Google treats their secret as non-confidential);
; the file stays out of git only so forks configure their own project.
Source: "..\..\host-oauth.env"; DestDir: "{app}"; Flags: ignoreversion
; GNU toolchain runtimes. Without them next to the exe it only works where
; mingw is on PATH, and the SYSTEM service fails at load (SCM error 1053).
Source: "C:\Program Files\mingw64\bin\libstdc++-6.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "C:\Program Files\mingw64\bin\libgcc_s_seh-1.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "C:\Program Files\mingw64\bin\libwinpthread-1.dll"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Upgrading from the split host build: the service now points at planetdesk.exe.
Type: files; Name: "{app}\planetdesk-host.exe"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Comment: "Open PlanetDesk"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; The controller starts in the tray at logon. The host body itself is started by
; the service below, so this key must point at the controller, not the old host.
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; \
  ValueName: "PlanetDesk"; ValueData: """{app}\{#MyAppExeName}"" --minimized"; \
  Flags: uninsdeletevalue

[Run]
; Windows' "allow access?" prompt, if dismissed, leaves a BLOCK rule for the
; exe that beats every allow rule. Drop all rules for the exe, then allow it
; outright (discovery, QUIC, WebTransport, WebRTC on any port).
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=all program=""{app}\{#MyAppExeName}"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#FirewallRuleApp}"" dir=in action=allow program=""{app}\{#MyAppExeName}"" enable=yes profile=any"; \
  StatusMsg: "Allowing PlanetDesk through Windows Firewall..."; Flags: runhidden waituntilterminated
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleDiscovery}"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#FirewallRuleDiscovery}"" dir=in action=allow protocol=UDP localport=47821 profile=any"; Flags: runhidden waituntilterminated
; Firewall: delete-then-add makes reinstall idempotent and avoids duplicate rules.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleQuic}"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#FirewallRuleQuic}"" dir=in action=allow protocol=UDP localport=47820 profile=any"; \
  StatusMsg: "Opening UDP 47820 for PlanetDesk..."; Flags: runhidden waituntilterminated
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleWebTransport}"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#FirewallRuleWebTransport}"" dir=in action=allow protocol=UDP localport=47822 profile=any"; \
  StatusMsg: "Opening UDP 47822 for PlanetDesk..."; Flags: runhidden waituntilterminated

; Register + start the LocalSystem supervisor last, so the ports are already
; open when it launches the host body in the active user session.
Filename: "{app}\{#MyAppExeName}"; Parameters: "--install-service"; \
  StatusMsg: "Registering the PlanetDesk service..."; Flags: runhidden waituntilterminated

; Open the app for the user who ran setup. Without this the only visible sign
; of the install was a silent host process until the next logon.
Filename: "{app}\{#MyAppExeName}"; Description: "Launch PlanetDesk"; Flags: nowait postinstall skipifsilent runasoriginaluser

; Silent update started from the open window of this PC: reopen that window.
Filename: "{app}\{#MyAppExeName}"; Flags: nowait runasoriginaluser; Check: ReopenWindow

; Any other silent update (automatic, or pushed by a remote controller): back to
; the tray with a short message, never a window. When the host service started
; Setup this runs as SYSTEM, and the exe hands over to the signed-in user.
Filename: "{app}\{#MyAppExeName}"; Parameters: "--minimized --updated"; \
  Flags: nowait runasoriginaluser; Check: RestartInTray

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleApp}"""; Flags: runhidden; RunOnceId: "PlanetDeskRemoveFirewallApp"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleDiscovery}"""; Flags: runhidden; RunOnceId: "PlanetDeskRemoveFirewallDiscovery"
; Order matters: stop the service (which also stops its session host), kill any
; leftover window-mode host, then remove the firewall rules.
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-service"; Flags: runhidden waituntilterminated; RunOnceId: "PlanetDeskRemoveService"
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden; RunOnceId: "PlanetDeskKillHost"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleQuic}"""; Flags: runhidden; RunOnceId: "PlanetDeskRemoveFirewallQuic"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRuleWebTransport}"""; Flags: runhidden; RunOnceId: "PlanetDeskRemoveFirewallWebTransport"

[UninstallDelete]
; The service log is machine-wide, not part of the per-user profile.
Type: filesandordirs; Name: "{commonappdata}\PlanetDesk"

[Code]
procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  // [Run] ignores exit codes, so verify the registration it just attempted.
  // Without this a silent failure leaves an install that looks fine but never
  // starts the host.
  if CurStep = ssDone then
  begin
    if (not Exec(ExpandConstant('{sys}\sc.exe'), 'query {#ServiceName}', '', SW_HIDE,
                 ewWaitUntilTerminated, ResultCode))
       or (ResultCode <> 0) then
    begin
      SuppressibleMsgBox('PlanetDesk installed, but its service could not be registered. ' +
                         'Run the installer as administrator, or start the service manually ' +
                         'from services.msc.', mbError, MB_OK, IDOK);
    end;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  // Stop the old supervisor before Setup overwrites the exe. It terminates the
  // session host it launched, so the file is no longer locked.
  if Exec(ExpandConstant('{sys}\sc.exe'), 'query {#ServiceName}', '', SW_HIDE,
          ewWaitUntilTerminated, ResultCode) and (ResultCode = 0) then
  begin
    Exec(ExpandConstant('{sys}\sc.exe'), 'stop {#ServiceName}', '', SW_HIDE,
         ewWaitUntilTerminated, ResultCode);
    // Give the supervisor time to terminate the session host it owns.
    Sleep(3000);
  end;
  // A host started by the user (window or console mode) also locks the exe and
  // binds the ports. Best effort: it may simply not be running.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#MyAppExeName}', '', SW_HIDE,
       ewWaitUntilTerminated, ResultCode);
  Sleep(500);
  Result := '';
end;

function CacheSetup: Boolean;
begin
  // Running from {app}\setup\PlanetDesk-Setup.exe (a local update): copying the
  // file onto itself fails, and the copy is already the right version.
  Result := CompareText(ExpandConstant('{srcexe}'),
    ExpandConstant('{app}\setup\{#MySetupName}')) <> 0;
end;

function ReopenWindow: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;

function RestartInTray: Boolean;
begin
  Result := WizardSilent and not ReopenWindow;
end;
