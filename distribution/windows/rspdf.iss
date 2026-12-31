; Inno Setup script for the RSPDF Windows x64 installer.
; Build with scripts/build-installer.ps1 after staging rspdf.exe and pdfium.dll.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef AppNumericVersion
  #define AppNumericVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\..\target\installer\stage"
#endif
#ifndef WizardBrandImage
  #define WizardBrandImage "..\..\target\installer\wizard-brand.png"
#endif

[Setup]
AppId={{5F1D9E3A-7C42-4A8B-9F21-3D6C0E7B1A55}
AppName=RSPDF
AppVersion={#AppVersion}
AppVerName=RSPDF {#AppVersion}
AppPublisher=RSPDF
AppPublisherURL=https://github.com/zerfert/RSPDF
AppSupportURL=https://github.com/zerfert/RSPDF/issues
AppUpdatesURL=https://github.com/zerfert/RSPDF/releases
VersionInfoVersion={#AppNumericVersion}
VersionInfoProductVersion={#AppNumericVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoCompany=RSPDF contributors
VersionInfoDescription=RSPDF Setup
VersionInfoProductName=RSPDF
VersionInfoCopyright=Copyright (c) 2026 RSPDF contributors
DefaultDirName={localappdata}\Programs\RSPDF
DefaultGroupName=RSPDF
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
SetupArchitecture=x64
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\..\target\installer
OutputBaseFilename=RSPDF-{#AppVersion}-Windows-x64-Setup
SetupIconFile=..\..\assets\branding\rspdf.ico
UninstallDisplayIcon={app}\rspdf.exe
UninstallDisplayName=RSPDF {#AppVersion}
WizardStyle=modern
WizardSmallImageFile=..\..\assets\branding\icon.png
WizardImageFile={#WizardBrandImage}
WizardSizePercent=126,120
UsePreviousTasks=no
LicenseFile=..\..\LICENSE-RSPDF
Compression=lzma2
SolidCompression=yes
ChangesAssociations=yes
CloseApplications=yes
SetupLogging=yes
LanguageDetectionMethod=uilanguage

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
english.TaskDefaultApp=Set RSPDF as default PDF reader (confirm in Windows)
spanish.TaskDefaultApp=Usar RSPDF para PDF (confirmar en Windows)

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "defaultapp"; Description: "{cm:TaskDefaultApp}"; Flags: unchecked

[Files]
Source: "{#StageDir}\rspdf.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\RSPDF"; Filename: "{app}\rspdf.exe"; WorkingDir: "{app}"
Name: "{group}\{cm:UninstallProgram,RSPDF}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\RSPDF"; Filename: "{app}\rspdf.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
; Per-user registration only. UserChoice is never written or changed.
Root: HKCU; Subkey: "Software\Classes\RSPDF.PDF"; ValueType: string; ValueName: ""; ValueData: "RSPDF PDF Document"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\RSPDF.PDF"; ValueType: string; ValueName: "FriendlyTypeName"; ValueData: "RSPDF PDF Document"
Root: HKCU; Subkey: "Software\Classes\RSPDF.PDF\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\rspdf.exe,0"
Root: HKCU; Subkey: "Software\Classes\RSPDF.PDF\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\rspdf.exe"" ""%1"""
Root: HKCU; Subkey: "Software\Classes\.pdf\OpenWithProgids"; ValueType: string; ValueName: "RSPDF.PDF"; ValueData: ""; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\Applications\rspdf.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "RSPDF"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\rspdf.exe\SupportedTypes"; ValueType: none; ValueName: ".pdf"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\rspdf.exe\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\rspdf.exe,0"
Root: HKCU; Subkey: "Software\Classes\Applications\rspdf.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\rspdf.exe"" ""%1"""
Root: HKCU; Subkey: "Software\RSPDF"; ValueType: none; ValueName: ""; ValueData: ""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\RSPDF\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "RSPDF"
Root: HKCU; Subkey: "Software\RSPDF\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "RSPDF PDF reader and editor"
Root: HKCU; Subkey: "Software\RSPDF\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: "{app}\rspdf.exe,0"
Root: HKCU; Subkey: "Software\RSPDF\Capabilities\FileAssociations"; ValueType: string; ValueName: ".pdf"; ValueData: "RSPDF.PDF"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "RSPDF"; ValueData: "Software\RSPDF\Capabilities"; Flags: uninsdeletevalue

[Code]
procedure InitializeWizard;
var
  ButtonWidth, RightEdge, Gap: Integer;
begin
  { Inno has already scaled the controls and measured the localized captions. }
  ButtonWidth := WizardForm.NextButton.Width;
  if WizardForm.BackButton.Width > ButtonWidth then
    ButtonWidth := WizardForm.BackButton.Width;
  if WizardForm.CancelButton.Width > ButtonWidth then
    ButtonWidth := WizardForm.CancelButton.Width;
  RightEdge := WizardForm.CancelButton.Left + WizardForm.CancelButton.Width;
  Gap := ScaleX(8);
  WizardForm.CancelButton.Width := ButtonWidth;
  WizardForm.CancelButton.Left := RightEdge - ButtonWidth;
  WizardForm.NextButton.Width := ButtonWidth;
  WizardForm.NextButton.Left := WizardForm.CancelButton.Left - Gap - ButtonWidth;
  WizardForm.BackButton.Width := ButtonWidth;
  WizardForm.BackButton.Left := WizardForm.NextButton.Left - Gap - ButtonWidth;
  if WizardForm.TasksList.MinItemHeight < ScaleY(22) then
    WizardForm.TasksList.MinItemHeight := ScaleY(22);
  WizardForm.TasksList.Offset := WizardForm.TasksList.Offset + ScaleX(8);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Version: TWindowsVersion;
  ResultCode: Integer;
begin
  if (CurStep <> ssDone) or WizardSilent or
     not WizardIsTaskSelected('defaultapp') then
    Exit;
  GetWindowsVersionEx(Version);
  if Version.Build >= 22000 then
    if ShellExec('open', 'ms-settings:defaultapps?registeredAppUser=RSPDF',
       '', '', SW_SHOWNORMAL, ewNoWait, ResultCode) then
      Exit;
  ShellExec('open', 'ms-settings:defaultapps', '', '', SW_SHOWNORMAL,
    ewNoWait, ResultCode);
end;
