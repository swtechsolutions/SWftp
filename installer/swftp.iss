; Inno Setup script for SWftp. Build with installer\build.ps1 (it passes AppVersion
; and makes sure swftp.exe and swftp.ico exist), or by hand:
;   ISCC /DAppVersion=0.1.0 installer\swftp.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

#define AppName "SWftp"
#define AppPublisher "Southwest Tech Solutions"
#define AppURL "https://swtechsolutions.ca"
#define AppExe "swftp.exe"

[Setup]
; Never change AppId: it is how upgrades and the uninstaller recognise SWftp.
AppId={{6B0E2C7A-3F4D-4E8B-9A51-2D7C8F1B5E36}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppCopyright=Copyright (C) 2026 {#AppPublisher}
VersionInfoVersion={#AppVersion}
VersionInfoCompany={#AppPublisher}
VersionInfoDescription={#AppName} Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Installs for all users by default (needs admin); the user can choose "only for me"
; instead, and /CURRENTUSER or /ALLUSERS select it on the command line.
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=swftp.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
; Shown as the "License Agreement" page of the setup wizard.
LicenseFile=..\LICENSE
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename=SWftp-{#AppVersion}-setup
; Close a running SWftp before replacing it, and restart it afterwards if it was open.
CloseApplications=yes
RestartApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\swftp-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; DestName: "README.txt"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "FTP, FTPS, SFTP and S3 file transfer"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

; Settings, saved sites and the transfer queue (%APPDATA%\Southwest Tech Solutions\SWftp)
; and stored passwords are kept on uninstall, like FileZilla, so a reinstall keeps them.
