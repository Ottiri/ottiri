; The installer for Windows, made with Inno Setup 6. For one user, without administrator rights.
;
;   iscc /DPair=FOLDER-OF-THE-PROGRAMS /DVersion=0.3.22 /DCommit=0123456789ab /O"TARGET" ottiri.iss
;
; Every build has a folder of its own, as updates make them: the running one is never replaced.
; The start menu names the build that was installed; its window opens the one that the profile
; was moved to since.

[Setup]
AppId={{6E0B1C52-6B1B-4C0B-9E0C-0D7A0F3B6A11}
AppName=Ottiri
AppVersion={#Version}
AppPublisher=Ottiri
AppPublisherURL=https://ottiri.com
DefaultDirName={localappdata}\Programs\Ottiri
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 of 2018 has the console functions that the Host needs.
MinVersion=10.0.17763
OutputBaseFilename=Ottiri-{#Version}-setup
SetupIconFile=ottiri.ico
UninstallDisplayIcon={app}\{#Commit}\ottiri.exe
UninstallDisplayName=Ottiri
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
CloseApplications=no

[Files]
Source: "{#Pair}\ottiri.exe"; DestDir: "{app}\{#Commit}"
Source: "{#Pair}\ottirid.exe"; DestDir: "{app}\{#Commit}"
Source: "{#Pair}\conpty.dll"; DestDir: "{app}\{#Commit}"
Source: "{#Pair}\OpenConsole.exe"; DestDir: "{app}\{#Commit}"
Source: "console-license.txt"; DestDir: "{app}"
Source: "..\..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"

[Icons]
; Windows shows notifications only for a program with an entry like this.
Name: "{autoprograms}\Ottiri"; Filename: "{app}\{#Commit}\ottiri.exe"; AppUserModelID: "com.ottiri.desktop"

[Registry]
; The Host starts when the user signs in, so that other computers and phones reach this one.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Ottiri"; ValueData: """{app}\{#Commit}\ottiri.exe"" --host"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#Commit}\ottiri.exe"; Description: "Open Ottiri"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Also the builds that updates brought. Sessions and settings stay in the profile.
Type: filesandordirs; Name: "{app}"

[Code]
{ Programs that run cannot be removed. Only those of the builds are ended: this one, which lies
  beside them, has to go on. }
procedure EndPrograms();
var
  Code: Integer;
  Folder: String;
begin
  Folder := ExpandConstant('{app}') + '\';
  StringChangeEx(Folder, '''', '''''', True);
  { Not Get-Process: started from here, a program of 32 bits, it knows no path of a program of 64. }
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and ' +
    '$_.ExecutablePath.StartsWith(''' + Folder + ''', ''OrdinalIgnoreCase'') -and $_.Name -notlike ''unins*'' } | ' +
    'ForEach-Object { Stop-Process -Force -Id $_.ProcessId }; Start-Sleep 1"', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function InitializeUninstall(): Boolean;
begin
  Result := UninstallSilent() or (MsgBox('Ottiri ends its terminals and agents now. Your projects and settings stay. Remove it?',
    mbConfirmation, MB_YESNO) = IDYES);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if Step = usUninstall then EndPrograms();
end;
