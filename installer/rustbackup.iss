; Builds rustbackup-setup.exe, a fresh installation and an update in one file:
;   ISCC /DVersion=1.2.3 /DStage=folder installer\rustbackup.iss
; The folder holds the programs, and restic and wimlib in "tools".

[Setup]
AppId=rustbackup
AppName=rustbackup
AppVersion={#Version}
AppVerName=rustbackup {#Version}
AppPublisher=rustbackup
AppPublisherURL=https://github.com/odyss73/rustbackup
VersionInfoVersion={#Version}
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DefaultDirName={autopf}\rustbackup
DisableDirPage=yes
DisableProgramGroupPage=yes
UsePreviousAppDir=no
CloseApplications=no
WizardStyle=modern
SetupIconFile=..\crates\gui\assets\icon.ico
UninstallDisplayIcon={app}\rustbackup.exe
OutputDir=..
OutputBaseFilename=rustbackup-setup
Compression=lzma2
SolidCompression=yes
ShowLanguageDialog=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "el"; MessagesFile: "Greek.isl"

[CustomMessages]
en.StillRunning=The rustbackup service did not stop. Restart Windows and run this again.
el.StillRunning=Η υπηρεσία rustbackup δεν σταμάτησε. Κάνε επανεκκίνηση των Windows και τρέξε ξανά αυτό το αρχείο.
en.NotStarted=The rustbackup service did not start. Restart Windows. If that does not help, run this again.
el.NotStarted=Η υπηρεσία rustbackup δεν ξεκίνησε. Κάνε επανεκκίνηση των Windows. Αν δεν διορθωθεί, τρέξε ξανά αυτό το αρχείο.

[Files]
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Icons]
Name: "{autoprograms}\rustbackup"; Filename: "{app}\rustbackup.exe"; WorkingDir: "{app}"

[Run]
Filename: "{app}\rustbackup.exe"; Description: "{cm:LaunchProgram,rustbackup}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM rustbackup.exe"; Flags: runhidden; RunOnceId: "panel"
Filename: "{app}\rustbackup-service.exe"; Parameters: "uninstall"; Flags: runhidden; RunOnceId: "service"

[Code]
function RunHidden(const FileName, Params: String): Integer;
begin
  if not Exec(FileName, Params, '', SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
end;

{ findstr finds one of the states only while the service exists and is not stopped }
function ServiceRuns(): Boolean;
begin
  Result := RunHidden(ExpandConstant('{cmd}'),
    '/C sc query rustbackup | findstr /C:RUNNING /C:_PENDING') = 0;
end;

{ A running job ends here. The service continues it after the update. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  I: Integer;
begin
  Result := '';
  RunHidden(ExpandConstant('{sys}\sc.exe'), 'stop rustbackup');
  I := 0;
  while ServiceRuns() do begin
    I := I + 1;
    if I > 60 then begin
      Result := CustomMessage('StillRunning');
      Exit;
    end;
    Sleep(500);
  end;
  RunHidden(ExpandConstant('{sys}\taskkill.exe'), '/F /IM rustbackup.exe');
  Sleep(500);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    if RunHidden(ExpandConstant('{app}\rustbackup-service.exe'), 'setup') <> 0 then
      SuppressibleMsgBox(CustomMessage('NotStarted'), mbError, MB_OK, IDOK);
end;
