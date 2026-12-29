[Setup]
AppId=RemakeLive.DenoiseTray
AppName=Denoised Microphone
AppVersion={#Version}
DefaultDirName={localappdata}\denoise-tray
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
OutputDir=target\package-windows
OutputBaseFilename=denoise-tray-v{#Version}-windows-x86_64-Setup
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=no
WizardStyle=modern
UninstallDisplayIcon={app}\denoise-tray.exe
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[CustomMessages]
en.Cable=If you need a virtual microphone, approve VB-Audio's installer and click Install Driver. Restart Windows afterwards. Filtering starts at the next sign-in. VB-CABLE is donationware. Contributions are welcome at www.vb-cable.com.
es.Cable=Si necesitas un micrófono virtual, acepta el instalador de VB-Audio y pulsa Install Driver. Reinicia Windows. El filtro se activará al iniciar sesión. VB-CABLE de VB-Audio se financia con donaciones. Puedes colaborar en www.vb-cable.com.
en.StartMic=Open Denoised Microphone and start filtering my microphone
es.StartMic=Abrir Denoised Microphone y empezar a filtrar mi micrófono
en.Call=In your call app, choose the microphone shown under Devices (usually CABLE Output).
es.Call=En tu aplicación de llamadas, elige el micrófono de Dispositivos (normalmente CABLE Output).
en.Reboot=Restart Windows to finish installing VB-CABLE. Denoised Microphone will open at your next sign-in.
es.Reboot=Reinicia Windows para terminar de instalar VB-CABLE. Denoised Microphone se abrirá al iniciar sesión.
en.Missing=The virtual microphone is unavailable. Enable both cable devices in Windows or run Setup again.
es.Missing=El micrófono virtual no está disponible. Activa ambos extremos del cable en Windows o vuelve a ejecutar el instalador.

[Files]
Source: "{#Stage}\*"; Excludes: "Install.cmd,setup-windows.ps1"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion
Source: "{#CableDir}\*"; DestDir: "{tmp}\VB-CABLE"; Flags: deleteafterinstall; Check: not WizardSilent

[Icons]
Name: "{userprograms}\Denoised Microphone"; Filename: "{app}\denoise-tray.exe"

[Run]
Filename: "{app}\denoise-tray.exe"; Parameters: "--start"; Description: "{cm:StartMic}"; Flags: postinstall nowait skipifsilent; Check: CanStart

[Code]
var
  Ready, InstalledDriver: Boolean;

function CanStart: Boolean;
begin
  Result := Ready;
end;

procedure InitializeWizard;
begin
  WizardForm.ReadyMemo.ScrollBars := ssVertical;
  WizardForm.ReadyMemo.WordWrap := True;
end;

function UpdateReadyMemo(Space, NewLine, UserInfo, DirInfo, TypeInfo, ComponentsInfo, GroupInfo, TasksInfo: String): String;
begin
  Result := CustomMessage('Cable') + NewLine + NewLine + CustomMessage('Call');
end;

function Probe: Integer;
begin
  if not Exec(ExpandConstant('{app}\denoise-tray.exe'), '--check-cable', '', SW_HIDE,
              ewWaitUntilTerminated, Result) then
    Result := -1;
end;

function DriverPresent: Boolean;
begin
  Result := RegKeyExists(HKLM64, 'SYSTEM\CurrentControlSet\Services\VBAudioVACMME');
end;

procedure CurStepChanged(Step: TSetupStep);
var
  Status, ExitCode: Integer;
begin
  if (Step <> ssPostInstall) or WizardSilent then exit;
  Status := Probe;
  Ready := Status = 0;
  if (Status <> 2) or DriverPresent then exit;

  if ShellExec('runas', ExpandConstant('{tmp}\VB-CABLE\VBCABLE_Setup_x64.exe'),
               '', ExpandConstant('{tmp}\VB-CABLE'), SW_SHOWNORMAL,
               ewWaitUntilTerminated, ExitCode) then
  begin
    InstalledDriver := DriverPresent;
    if not InstalledDriver then Ready := Probe = 0;
  end;
end;

procedure CurPageChanged(Page: Integer);
begin
  if (Page <> wpFinished) or WizardSilent then exit;
  WizardForm.FinishedLabel.AutoSize := True;
  if InstalledDriver then
  begin
    if RegWriteStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\RunOnce',
        'DenoisedMicrophone', ExpandConstant('"{app}\denoise-tray.exe" --start')) then
      WizardForm.FinishedLabel.Caption := CustomMessage('Reboot') + #13#10 + CustomMessage('Call')
    else
      WizardForm.FinishedLabel.Caption := CustomMessage('Missing');
  end
  else if Ready then
    WizardForm.FinishedLabel.Caption := CustomMessage('Call')
  else
    WizardForm.FinishedLabel.Caption := CustomMessage('Missing');
end;

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\RunOnce"; ValueName: "DenoisedMicrophone"; Flags: dontcreatekey uninsdeletevalue; ValueType: none
