; SPDX-License-Identifier: GPL-3.0-or-later
;
; Per-user Inno Setup script for VRC Stream Recorder.
;
; Build with scripts/build-installer.ps1, which passes AppVersion, SourceRoot,
; and OutputDir as preprocessor defines. Running ISCC directly also works from
; the repository root after scripts/stage-windows.ps1, using the defaults
; below.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

#ifndef SourceRoot
  #define SourceRoot "..\..\dist\windows"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
; Keep this AppId stable: it is the upgrade/uninstall identity.
AppId={{C4B1C6E2-6B9E-4D0A-9C7E-2F2B7A4B5D31}
AppName=VRC Stream Recorder
AppVersion={#AppVersion}
AppVerName=VRC Stream Recorder {#AppVersion}
AppPublisher=TommyZ-7
AppPublisherURL=https://github.com/TommyZ-7/vrc-stream-recorder
AppSupportURL=https://github.com/TommyZ-7/vrc-stream-recorder/issues
AppUpdatesURL=https://github.com/TommyZ-7/vrc-stream-recorder/releases
DefaultDirName={localappdata}\Programs\VRCStreamRecorder
DefaultGroupName=VRC Stream Recorder
DisableProgramGroupPage=yes
; Per-user installation: no elevation, no machine-wide state.
PrivilegesRequired=lowest
; The application requires Windows 11 (build 22000 or later) x86_64.
MinVersion=10.0.22000
ArchitecturesAllowed=x64
OutputDir={#OutputDir}
OutputBaseFilename=VRCStreamRecorder-{#AppVersion}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\vrc-stream-recorder.exe
UninstallDisplayName=VRC Stream Recorder {#AppVersion}
LicenseFile=..\..\LICENSE
CloseApplications=no
RestartApplications=no
SetupLogging=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[CustomMessages]
english.SettingsShortcut=Settings
japanese.SettingsShortcut=設定
english.CreateDesktopIcon=Create a &desktop shortcut
japanese.CreateDesktopIcon=デスクトップにショートカットを作成(&D)
english.AutoStart=Start VRC Stream Recorder when I sign in
japanese.AutoStart=Windows 起動時に VRC Stream Recorder を自動起動する
english.LaunchApp=Launch VRC Stream Recorder
japanese.LaunchApp=VRC Stream Recorder を起動する

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "{cm:AutoStart}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; The staged tree already contains the application, trimmed GStreamer runtime,
; and license files. Inno removes every installed file on uninstall.
Source: "{#SourceRoot}\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Icons]
Name: "{group}\VRC Stream Recorder"; Filename: "{app}\vrc-stream-recorder.exe"; WorkingDir: "{app}"
Name: "{group}\{cm:SettingsShortcut}"; Filename: "{app}\vrc-stream-recorder.exe"; Parameters: "--show-settings"; WorkingDir: "{app}"
Name: "{group}\{cm:UninstallProgram,VRC Stream Recorder}"; Filename: "{uninstallexe}"
Name: "{userdesktop}\VRC Stream Recorder"; Filename: "{app}\vrc-stream-recorder.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
; The optional task writes the same HKCU Run value the application manages
; from its settings UI. uninsdeletevalue keeps uninstall and the UI in sync.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "VRCStreamRecorder"; ValueData: """{app}\vrc-stream-recorder.exe"" --autostart"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
; Interactive install shows the launch checkbox; silent installs and silent
; updates always relaunch without opening the settings window. Removing
; skipifsilent from this section is what keeps an updated app running, so do not
; add it back. The updater passes /CLOSEAPPLICATIONS so setup can replace the
; executable; that closes the old instance, and these entries start the new one
; after setup finishes.
Filename: "{app}\vrc-stream-recorder.exe"; Description: "{cm:LaunchApp}"; WorkingDir: "{app}"; Flags: nowait postinstall; Check: not WizardSilent
Filename: "{app}\vrc-stream-recorder.exe"; Parameters: "--autostart"; WorkingDir: "{app}"; Flags: nowait; Check: WizardSilent

[UninstallRun]
; Belt and braces for an autostart value left by an older install or by the
; application's settings UI.
Filename: "{sys}\reg.exe"; Parameters: "delete ""HKCU\Software\Microsoft\Windows\CurrentVersion\Run"" /v VRCStreamRecorder /f"; Flags: runhidden; RunOnceId: "RemoveAutostart"
