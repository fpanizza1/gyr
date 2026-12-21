; Gyr's Windows installer (Inno Setup 6). Built by windows/build.sh, which passes the version:
;   ISCC.exe /DAppVersion=0.1.0 windows\gyr.iss
; Installs per user (no admin prompt) into %LOCALAPPDATA%\Programs\Gyr, with a Start menu entry,
; an optional desktop shortcut and an uninstaller. Settings (%APPDATA%\gyr) are left alone.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
; Never change AppId: it is how a new version finds and upgrades the installed one.
AppId={{2BD62F98-586E-4D37-A0CC-06FE295C58B3}
AppName=Gyr
AppVersion={#AppVersion}
AppVerName=Gyr {#AppVersion}
AppPublisher=Gyr
AppPublisherURL=https://github.com/fpanizza1/gyr
AppSupportURL=https://github.com/fpanizza1/gyr/issues
DefaultDirName={autopf}\Gyr
DefaultGroupName=Gyr
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\LICENSE
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\gyr.exe
UninstallDisplayName=Gyr
OutputDir=..\target\windows
OutputBaseFilename=gyr-{#AppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\gyr.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\Gyr"; Filename: "{app}\gyr.exe"
Name: "{autodesktop}\Gyr"; Filename: "{app}\gyr.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\gyr.exe"; Description: "{cm:LaunchProgram,Gyr}"; Flags: nowait postinstall skipifsilent
; An update from the app itself runs this installer silently (src/update.rs): start it again.
Filename: "{app}\gyr.exe"; Flags: nowait; Check: WizardSilent
