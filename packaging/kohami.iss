[Setup]
AppId=app.kohami.Kohami
AppName=Kohami
AppVersion={#ReleaseTag}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={localappdata}\Programs\Kohami
DisableDirPage=yes
DisableProgramGroupPage=yes
SetupIconFile=..\dist\kohami.ico
UninstallDisplayIcon={app}\kohami.ico
OutputDir=..\dist
OutputBaseFilename=Kohami-Setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "..\target\release\kohami.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\DirectML.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\vendor\vc-convert\LICENSE"; DestDir: "{app}\licenses"; DestName: "vc-convert.txt"; Flags: ignoreversion
Source: "..\voice\vocal-model.LICENSE"; DestDir: "{app}\licenses"; DestName: "vocal-model.txt"; Flags: ignoreversion
Source: "..\dist\kohami.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Redist}\*.dll"; DestDir: "{app}"

[Icons]
Name: "{autoprograms}\Kohami"; Filename: "{app}\kohami.exe"; IconFilename: "{app}\kohami.ico"

[Run]
Filename: "{app}\kohami.exe"; Description: "Launch Kohami"; Flags: nowait postinstall skipifsilent
