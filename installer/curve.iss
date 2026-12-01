; Installateur Windows de Curve (Inno Setup 6).
; Compilation : ISCC /DAppVersion=0.1.0 installer\curve.iss   ->   dist\Curve-Setup-0.1.0.exe
; Prérequis : cargo build --release -p curve-gui -p curve-cli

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
OutputDir=..\dist
OutputBaseFilename=Curve-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; installation pour l'utilisateur courant par défaut : pas besoin des droits administrateur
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
; curve.exe sert à décoder les fichiers RAW dans un processus isolé : il doit rester à côté de l'interface
Source: "..\target\release\curve-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\curve.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Curve"; Filename: "{app}\curve-gui.exe"
Name: "{autodesktop}\Curve"; Filename: "{app}\curve-gui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\curve-gui.exe"; Description: "{cm:LaunchProgram,Curve}"; Flags: nowait postinstall skipifsilent
