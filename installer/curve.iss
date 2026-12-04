; Windows installer for Curve (Inno Setup 6).
; Build: ISCC /DAppVersion=0.1.0 installer\curve.iss   ->   dist\Curve-Setup-0.1.0.exe
; Prerequisite: cargo build --release -p curve-gui -p curve-cli

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{6F0C2B7A-4D1E-4B8E-9A55-3C7E1D2A9B41}
AppName=Curve
AppVersion={#AppVersion}
AppPublisher=Curve
AppPublisherURL=https://github.com/alexsnti/Curve
AppSupportURL=https://github.com/alexsnti/Curve/issues
DefaultDirName={autopf}\Curve
DefaultGroupName=Curve
UninstallDisplayIcon={app}\curve-gui.exe
SetupIconFile=..\assets\icon\curve.ico
OutputDir=..\dist
OutputBaseFilename=Curve-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; install for the current user by default: no administrator rights needed
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DisableProgramGroupPage=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; curve.exe decodes RAW files in an isolated process: it must stay next to the GUI executable
Source: "..\target\release\curve-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\curve.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
; built-in paper data derived from spektrafilm (CC BY-SA 4.0): license and changes
Source: "..\crates\curve-core\papers\SPEKTRAFILM_LICENSE.txt"; DestDir: "{app}\papers"; Flags: ignoreversion
Source: "..\crates\curve-core\papers\CHANGELOG.txt"; DestDir: "{app}\papers"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Curve"; Filename: "{app}\curve-gui.exe"
Name: "{autodesktop}\Curve"; Filename: "{app}\curve-gui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\curve-gui.exe"; Description: "{cm:LaunchProgram,Curve}"; Flags: nowait postinstall skipifsilent
