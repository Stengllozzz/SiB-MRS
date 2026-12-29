; Скрипт установщика SiB-MRS для Inno Setup 6.3+.
; Собирает установщик Windows x64 с установкой в Program Files,
; выбором папки назначения и запуском программы после установки.

#define MyAppName "SiB-MRS"
#ifndef MyAppVersion
  #define MyAppVersion "1.2.1"
#endif
#define MyAppPublisher "SiB-MRS contributors"
#define MyAppURL "https://github.com/Stengllozzz/SiB-MRS"
#define MyAppExeName "sib-mrs.exe"

[Setup]
AppId={{8D1F5C0E-6B4A-4E2F-9A7C-3D5E8F1B2C4A}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
AppCopyright=MIT License
AppComments=Лёгкий нативный музыкальный плеер на Rust (iced + rodio) с локальной библиотекой и веб-плеерами через WebView2.
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
AllowNoIcons=yes
LicenseFile=..\LICENSE
SetupIconFile=..\assets\logo.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=SiB-MRS-Setup-{#MyAppVersion}-x64
PrivilegesRequired=admin

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[Messages]
WelcomeLabel1=Добро пожаловать в установку SiB-MRS
WelcomeLabel2=SiB-MRS — лёгкий нативный музыкальный плеер на Rust (iced + rodio) с локальной библиотекой и веб-плеерами через WebView2.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Запустить {#MyAppName}"; Flags: nowait postinstall skipifsilent
