; Inno Setup 6.3+ script for the Remote.rs Windows desktop client.
;
; Normally compiled by scripts/package-windows-installer.ps1, which passes:
;   /DAppVersion=<x.y.z> /DSourceExe=<remoters.exe> /DIconFile=<remoters.ico> /DOutputDir=<dist>
; It can also be compiled directly from the repository after a release build:
;   ISCC.exe packaging\windows\remoters.iss
;
; The installer defaults to a machine-wide install in Program Files (with an
; optional firewall rule) and lets the user switch to a per-user install in
; %LOCALAPPDATA%\Programs\Remote.rs that needs no administrator rights.

#define AppName "Remote.rs"
#define AppExeName "remoters.exe"
#define AppPublisher "Remote.rs"
#define AppURL "https://github.com/yongtong19/remoters"
#define DefaultPort "47821"
#define SignalPort "47822"

#ifndef RepoRoot
  #define RepoRoot AddBackslash(SourcePath) + "..\.."
#endif
#ifndef AppVersion
  #define AppVersion "0.4.6"
#endif
#ifndef SourceExe
  #define SourceExe RepoRoot + "\target\release\remoters.exe"
#endif
#ifndef IconFile
  #define IconFile RepoRoot + "\packaging\icons\remoters.ico"
#endif
#ifndef OutputDir
  #define OutputDir RepoRoot + "\dist"
#endif

#if !FileExists(SourceExe)
  #error "remoters.exe not found. Run 'cargo build --release --locked -p remoters' or pass /DSourceExe=<path>."
#endif

#define HaveIcon FileExists(IconFile)
#ifdef SudoVdaDir
  #if FileExists(AddBackslash(SudoVdaDir) + "SudoVDA.dll") && FileExists(AddBackslash(SudoVdaDir) + "Install-SudoVDA.ps1")
    #define HaveSudoVda 1
  #else
    #define HaveSudoVda 0
  #endif
#else
  #define HaveSudoVda 0
#endif

[Setup]
; Keep AppId stable forever: upgrades and uninstall entries are keyed on it.
AppId={{8C3F5B2E-7A4D-4E61-9B0A-52D1C3E7F9A4}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
; Machine-wide by default; the dialog offers "Install for me only" without UAC.
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1903 is the oldest supported desktop host.
MinVersion=10.0.18362
OutputDir={#OutputDir}
OutputBaseFilename=Remote.rs-Setup-{#AppVersion}-x64
#if HaveIcon
SetupIconFile={#IconFile}
#endif
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
ChangesAssociations=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "firewall"; Description: "Allow Remote.rs through Windows Firewall on private networks (TCP/UDP {#DefaultPort}-{#SignalPort})"; GroupDescription: "Network:"; Check: IsAdminInstallMode
#if HaveSudoVda
Name: "sudovda"; Description: "Install SudoVDA virtual display driver (recommended for headless / adaptive viewer resolution)"; GroupDescription: "Drivers:"; Check: IsAdminInstallMode
#endif

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExeName}"; Flags: ignoreversion
#if HaveIcon
Source: "{#IconFile}"; DestDir: "{app}"; DestName: "remoters.ico"; Flags: ignoreversion
#endif
#if HaveSudoVda
Source: "{#SudoVdaDir}\*"; DestDir: "{app}\drivers\sudovda"; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

[Icons]
#if HaveIcon
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\remoters.ico"; Comment: "Low-latency remote desktop"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\remoters.ico"; Comment: "Low-latency remote desktop"; Tasks: desktopicon
#else
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Comment: "Low-latency remote desktop"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Comment: "Low-latency remote desktop"; Tasks: desktopicon
#endif

[Run]
; Remove any stale rules first so reinstalling never stacks duplicates.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Remote.rs (UDP)"""; Flags: runhidden; Tasks: firewall
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Remote.rs (TCP)"""; Flags: runhidden; Tasks: firewall
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Remote.rs (UDP)"" dir=in action=allow protocol=UDP localport={#DefaultPort}-{#SignalPort} program=""{app}\{#AppExeName}"" profile=private,domain enable=yes"; Flags: runhidden; StatusMsg: "Adding Windows Firewall rules..."; Tasks: firewall
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Remote.rs (TCP)"" dir=in action=allow protocol=TCP localport={#DefaultPort}-{#SignalPort} program=""{app}\{#AppExeName}"" profile=private,domain enable=yes"; Flags: runhidden; Tasks: firewall
#if HaveSudoVda
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\drivers\sudovda\Install-SudoVDA.ps1"" -Quiet"; Flags: runhidden waituntilterminated; StatusMsg: "Installing SudoVDA virtual display driver..."; Tasks: sudovda
#endif
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Harmless no-ops when the firewall task was not selected.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Remote.rs (UDP)"""; Flags: runhidden; RunOnceId: "DelFirewallUdp"; Check: IsAdminInstallMode
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Remote.rs (TCP)"""; Flags: runhidden; RunOnceId: "DelFirewallTcp"; Check: IsAdminInstallMode

[UninstallDelete]
Type: dirifempty; Name: "{app}"

[Code]
var
  ServiceWasRunning: Boolean;

function IsRemotersServiceRunning: Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec(
    ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -Command "if ((Get-Service -Name ''RemotersService'' -ErrorAction SilentlyContinue).Status -eq ''Running'') { exit 0 } else { exit 1 }"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode
  ) and (ResultCode = 0);
end;

procedure StopRemotersProcesses;
var
  ResultCode: Integer;
begin
  if IsAdminInstallMode then begin
    Exec(ExpandConstant('{sys}\sc.exe'), 'stop RemotersService', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec(
      ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
      '-NoProfile -Command "$s = Get-Service -Name ''RemotersService'' -ErrorAction SilentlyContinue; if ($s -and $s.Status -ne ''Stopped'') { $s.WaitForStatus(''Stopped'', [TimeSpan]::FromSeconds(8)) }"',
      '', SW_HIDE, ewWaitUntilTerminated, ResultCode
    );
  end;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#AppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  ServiceWasRunning := IsAdminInstallMode and IsRemotersServiceRunning;
  StopRemotersProcesses;
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if (CurStep = ssPostInstall) and ServiceWasRunning and IsAdminInstallMode then begin
    Exec(ExpandConstant('{sys}\sc.exe'), 'start RemotersService', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
#if HaveSudoVda
var
  ResultCode: Integer;
  ScriptPath: string;
#endif
begin
  if CurUninstallStep = usUninstall then begin
    StopRemotersProcesses;
#if HaveSudoVda
    ScriptPath := ExpandConstant('{app}\drivers\sudovda\Install-SudoVDA.ps1');
    if IsAdminInstallMode and (not UninstallSilent) and FileExists(ScriptPath) then begin
      if MsgBox('Do you also want to remove the SudoVDA virtual display driver?' #13#10 '(Choose No if another app such as Apollo uses it.)', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then begin
        Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
          '-NoProfile -ExecutionPolicy Bypass -File "' + ScriptPath + '" -Uninstall -Quiet',
          '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      end;
    end;
#endif
  end;
end;
