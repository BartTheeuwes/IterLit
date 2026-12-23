; Inno Setup 6 script for IterLit (All-in-One Windows x64 Installer)
; Bundles iterlit.exe, PDFium, ONNX Runtime, all 4 offline AI panel-detection & OCR models,
; the Global Word Plugin (IterLit.dotm), and the Browser Extension into one single installer.
;
; Built automatically by scripts/package_release.py and .github/workflows/release.yml:
;   ISCC.exe /DMyAppVersion=0.1.0 /DStageDir=... /DOutDir=... /DSourceRoot=... installer\iterlit.iss

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\dist\_stage\IterLit"
#endif
#ifndef OutDir
  #define OutDir "..\dist"
#endif
#ifndef SourceRoot
  #define SourceRoot ".."
#endif

[Setup]
AppId={{8E9B3C7A-4F1D-4A2E-9C6B-7D5E1A3F2041}
AppName=IterLit
AppVersion={#MyAppVersion}
AppVerName=IterLit {#MyAppVersion}
AppPublisher=Bart Theeuwes
AppPublisherURL=https://github.com/BartTheeuwes/IterLit
AppSupportURL=https://github.com/BartTheeuwes/IterLit/issues
AppUpdatesURL=https://github.com/BartTheeuwes/IterLit/releases
DefaultDirName={autopf}\IterLit
DefaultGroupName=IterLit
AllowNoIcons=yes
LicenseFile={#SourceRoot}\LICENSE
SetupIconFile={#SourceRoot}\assets\icon.ico
UninstallDisplayIcon={app}\iterlit.exe
UninstallDisplayName=IterLit
OutputDir={#OutDir}
OutputBaseFilename=IterLit-Setup-x64
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
; Per-user install into %LOCALAPPDATA%\Programs\IterLit by default (no Admin / UAC needed),
; while still letting IT admins choose machine-wide install if desired.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
Compression=lzma2/normal
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
DisableProgramGroupPage=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\IterLit"; Filename: "{app}\iterlit.exe"; WorkingDir: "{app}"; IconFilename: "{app}\assets\icon.ico"
Name: "{autodesktop}\IterLit"; Filename: "{app}\iterlit.exe"; WorkingDir: "{app}"; IconFilename: "{app}\assets\icon.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\iterlit.exe"; Description: "{cm:LaunchProgram,IterLit}"; Flags: nowait postinstall skipifsilent
