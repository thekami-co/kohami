[Setup]
AppId=app.kohami.Kohami
AppName=Kohami
AppVersion={#ReleaseTag}
AppVerName=Kohami {#ReleaseTag}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={localappdata}\Programs\Kohami
DisableDirPage=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
SetupIconFile=..\assets\brand\kohami.ico
UninstallDisplayIcon={app}\kohami.ico
OutputDir=..\dist
OutputBaseFilename=Kohami-Setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern dynamic windows11
WizardSizePercent=115,100
WizardSmallImageFile=setup-icon.png
WizardSmallImageFileDynamicDark=setup-icon.png
WizardImageFile=setup-finish.png
WizardImageFileDynamicDark=setup-finish.png

[Messages]
SetupWindowTitle=%1 Setup
WizardSelectDir=Install Kohami
SelectDirDesc=For your Windows account only.
SelectDirBrowseLabel=Installation folder
ButtonWizardBrowse=&Browse...
BrowseDialogTitle=Choose an installation folder
DiskSpaceMBLabel=[mb] MB of free space required
DiskSpaceGBLabel=[gb] GB of free space required
WizardInstalling=Installing Kohami
InstallingLabel=Copying files to your installation folder.
FinishedHeadingLabel=Kohami is installed
FinishedLabel=You can open Kohami from the Start menu.
ClickFinish=

[Files]
Source: "..\target\release\kohami.exe"; DestDir: "{app}"; Flags: ignoreversion
#include "..\target\release\transcribe.iss"
Source: "..\voice\transcribe.LICENSE"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\voice\transcribe.THIRD-PARTY-LICENSES"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\target\release\DirectML.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\vendor\vc-convert\LICENSE"; DestDir: "{app}\licenses"; DestName: "vc-convert.txt"; Flags: ignoreversion
Source: "..\voice\vocal-model.LICENSE"; DestDir: "{app}\licenses"; DestName: "vocal-model.txt"; Flags: ignoreversion
Source: "..\assets\brand\kohami.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Redist}\*.dll"; DestDir: "{app}"

[Icons]
Name: "{autoprograms}\Kohami"; Filename: "{app}\kohami.exe"; IconFilename: "{app}\kohami.ico"

[Run]
Filename: "{app}\kohami.exe"; Description: "Launch Kohami"; Flags: nowait postinstall skipifsilent

[Code]
procedure InitializeWizard;
begin
  with WizardForm do
  begin
    MainPanel.Top := ScaleY(28);
    IncTopDecHeight(InnerNotebook, MainPanel.Top);
    PageNameLabel.Left := InnerNotebook.Left;
    PageNameLabel.Font.Size := 15;
    PageNameLabel.Height := ScaleY(26);
    PageDescriptionLabel.Left := PageNameLabel.Left;
    PageDescriptionLabel.Top := PageNameLabel.Top + PageNameLabel.Height + ScaleY(2);
    WizardSmallBitmapImage.Left := InnerNotebook.Left + InnerNotebook.Width - WizardSmallBitmapImage.Width;

    SelectDirBitmapImage.Hide;
    SelectDirLabel.Hide;
    SelectDirBrowseLabel.Font.Style := [fsBold];
    SelectDirBrowseLabel.FocusControl := DirEdit;
    SelectDirBrowseLabel.Top := DirEdit.Top - SelectDirBrowseLabel.Height - ScaleY(6);
    DiskSpaceLabel.Top := DirEdit.Top + DirEdit.Height + ScaleY(8);

    FinishedHeadingLabel.Left := WizardBitmapImage2.Width + ScaleX(28);
    FinishedHeadingLabel.Top := FinishedPage.Height div 4;
    FinishedLabel.Left := FinishedHeadingLabel.Left;
    FinishedLabel.Top := FinishedHeadingLabel.Top + FinishedHeadingLabel.Height + ScaleY(10);
    RunList.Left := FinishedLabel.Left;
    FinishedLabel.Width := FinishedPage.Width - FinishedLabel.Left - ScaleX(20);
    FinishedHeadingLabel.Width := FinishedLabel.Width;
    RunList.Width := FinishedLabel.Width;

    CancelButton.Left := InnerNotebook.Left + InnerNotebook.Width - CancelButton.Width;
    NextButton.Left := CancelButton.Left - NextButton.Width - ScaleX(10);
    BackButton.Left := NextButton.Left - BackButton.Width - ScaleX(10);
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectDir then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall)
  else if CurPageID = wpFinished then
    WizardForm.NextButton.Left := WizardForm.CancelButton.Left;
end;
