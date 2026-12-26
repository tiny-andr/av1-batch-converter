; Anque Video Converter installer script
; Build: build.bat (passes /DMyAppVersion=<version>) or:
; "C:\Users\Administrator\InnoSetup6\ISCC.exe" /DMyAppVersion=1.0.4 installer\anque-video-converter.iss

; No fallback version: a compile without the Cargo.toml-derived /DMyAppVersion
; must fail instead of silently producing an installer named for 0.0.0.
#ifndef MyAppVersion
  #error MyAppVersion is not defined. Compile through build.bat or pass /DMyAppVersion=<x.y.z>.
#endif

#define MyAppName "Anque Video Converter"
#define MyAppExe "anque_video_converter.exe"
#define MyAppPublisher "tiny-andr"
#define MyAppURL "https://github.com/tiny-andr/anque-video-converter"
; HKCU\Software\Microsoft\Windows\CurrentVersion\Run value name (also removed on uninstall).
#define MyAutostartValueName "AnqueVideoConverter"

[Setup]
AppId={{2BDCDC4F-F882-4B95-A8E9-E55921A010BD}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=AnqueVideoConverter-v{#MyAppVersion}-win-x64
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExe}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no
VersionInfoCompany={#MyAppPublisher}
VersionInfoProductName={#MyAppName}
VersionInfoDescription={#MyAppName} Installer
VersionInfoVersion={#MyAppVersion}
VersionInfoCopyright=MIT License. Bundles FFmpeg (GPLv3) by FFmpeg developers.

[Languages]
; The app ships Simplified Chinese, English and Japanese UI; the installer
; offers the same three languages in its startup language picker.
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[CustomMessages]
chinesesimplified.AutostartTask=开机时自动启动 {#MyAppName}
chinesesimplified.ShellMenuLabel=使用 {#MyAppName} 打开
chinesesimplified.UninstallKillFailed=无法结束正在从安装目录运行的程序，卸载已取消，尚未删除任何文件。
chinesesimplified.WaitForExitFailed=正在运行的程序没有及时退出，更新已取消，尚未更改任何文件。
english.AutostartTask=Start {#MyAppName} when Windows starts
english.ShellMenuLabel=Open with {#MyAppName}
english.UninstallKillFailed=A program running from the installation folder could not be stopped, so uninstall was cancelled. No files were removed.
english.WaitForExitFailed=The running program did not exit in time, so the update was cancelled. No files were changed.
japanese.AutostartTask=Windows の起動時に {#MyAppName} を自動で起動する
japanese.ShellMenuLabel={#MyAppName} で開く
japanese.UninstallKillFailed=インストールフォルダーから実行中のプログラムを終了できなかったため、アンインストールを中止しました。ファイルは削除されていません。
japanese.WaitForExitFailed=実行中のプログラムが時間内に終了しなかったため、更新を中止しました。ファイルは変更されていません。

[Tasks]
; Desktop shortcut is checked by default.
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
; Start with Windows is opt-in only (unchecked by default).
Name: "autostart"; Description: "{cm:AutostartTask}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#MyAppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\vendor\libmpv\libmpv-2.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\vendor\mesa\opengl32.dll"; DestDir: "{app}\mesa"; Flags: ignoreversion
Source: "..\vendor\mesa\libgallium_wgl.dll"; DestDir: "{app}\mesa"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\FFmpeg-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Retired from older releases; the current installer no longer ships this file.
Type: files; Name: "{app}\FFmpeg-README.txt"

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExe}"; Tasks: desktopicon

; Per-user Explorer verbs for the same ten video extensions the app imports.
; The app refreshes these on launch (portable/moved copies included); the
; installer also makes them available before first launch and removes only our
; own AnqueVideoConverter.Open key on uninstall. Explorer passes one selected
; file per launched process; --shell-open hands every path to one window.
[Registry]
; Optional autostart (task is unchecked by default). The uninstaller deletes
; this exact value; [Code] also clears StartupApproved state.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#MyAutostartValueName}"; ValueData: """{app}\{#MyAppExe}"""; Tasks: autostart; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mp4\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mp4\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mp4\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mp4\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mov\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mov\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mov\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mov\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mkv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mkv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mkv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mkv\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.avi\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.avi\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.avi\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.avi\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.wmv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.wmv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.wmv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.wmv\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.flv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.flv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.flv\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.flv\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.webm\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.webm\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.webm\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.webm\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m4v\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m4v\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m4v\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m4v\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mts\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mts\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mts\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.mts\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m2ts\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: ""; ValueData: "{cm:ShellMenuLabel}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m2ts\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m2ts\shell\AnqueVideoConverter.Open"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExe},0"
Root: HKCU; Subkey: "Software\Classes\SystemFileAssociations\.m2ts\shell\AnqueVideoConverter.Open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExe}"" --shell-open ""%1"""; Flags: uninsdeletekey

[Run]
; Finish-page "launch now" checkbox is checked by default (postinstall);
; silent installs skip it.
Filename: "{app}\{#MyAppExe}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
; Silent self-upgrade relaunch: only when the in-app updater passed /RELAUNCH=1.
; The relaunched process receives the one-time report written by the updater.
Filename: "{app}\{#MyAppExe}"; Parameters: "--update-result ""{localappdata}\anque-video-converter\updates\installed-{#MyAppVersion}.json"""; WorkingDir: "{app}"; Flags: nowait; Check: RelaunchRequested

[Code]
type
  TProcessEntry32W = record
    dwSize: DWORD;
    cntUsage: DWORD;
    th32ProcessID: DWORD;
    th32DefaultHeapID: DWORD;
    th32ModuleID: DWORD;
    cntThreads: DWORD;
    th32ParentProcessID: DWORD;
    pcPriClassBase: Longint;
    dwFlags: DWORD;
    szExeFile: array[0..259] of Char;
  end;

const
  PROCESS_SYNCHRONIZE = $00100000;
  PROCESS_TERMINATE = $0001;
  PROCESS_QUERY_LIMITED_INFORMATION = $1000;
  TH32CS_SNAPPROCESS = $00000002;
  INVALID_HANDLE_VALUE = $FFFFFFFF;
  MAX_EXE_PATH = 1024;
  WAIT_SIGNALED = 0;
  ERROR_INVALID_PARAMETER = 87;
  KILL_WAIT_MS = 10000;
  { How long a silent self-upgrade waits for the app that launched us to exit. }
  SELF_UPDATE_WAIT_MS = 120000;

function WinOpenProcess(DesiredAccess: DWORD; InheritHandle: BOOL; ProcessId: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WinTerminateProcess(Process: THandle; ExitCode: DWORD): BOOL;
  external 'TerminateProcess@kernel32.dll stdcall';
function WinGetCurrentProcessId: DWORD;
  external 'GetCurrentProcessId@kernel32.dll stdcall';
function WinCreateToolhelp32Snapshot(Flags, ProcessId: DWORD): DWORD;
  external 'CreateToolhelp32Snapshot@kernel32.dll stdcall';
function WinProcess32First(Snapshot: DWORD; var Entry: TProcessEntry32W): BOOL;
  external 'Process32FirstW@kernel32.dll stdcall';
function WinProcess32Next(Snapshot: DWORD; var Entry: TProcessEntry32W): BOOL;
  external 'Process32NextW@kernel32.dll stdcall';
function WinQueryFullProcessImageName(Process: THandle; Flags: DWORD; ExeName: String; var Size: DWORD): BOOL;
  external 'QueryFullProcessImageNameW@kernel32.dll stdcall';
function WinWaitForSingleObject(Handle: THandle; Milliseconds: DWORD): DWORD;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function WinCloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';
function WinGetLastError: DWORD;
  external 'GetLastError@kernel32.dll stdcall';

{ True only once the process object is signaled: all its threads, windows and
  handles are gone, so the old exe is no longer locked. OpenProcess failure is
  not success; only "no such process" counts as already exited. }
function WaitForPidToExit(ProcessId: DWORD; TimeoutMs: DWORD): Boolean;
var
  ProcessHandle: THandle;
  WaitResult: DWORD;
  LastError: DWORD;
begin
  Result := False;
  if ProcessId = 0 then
  begin
    Result := True;
    Exit;
  end;
  ProcessHandle := WinOpenProcess(PROCESS_SYNCHRONIZE, False, ProcessId);
  if ProcessHandle = 0 then
  begin
    LastError := WinGetLastError;
    Result := LastError = ERROR_INVALID_PARAMETER;
    Exit;
  end;
  WaitResult := WinWaitForSingleObject(ProcessHandle, TimeoutMs);
  WinCloseHandle(ProcessHandle);
  Result := WaitResult = WAIT_SIGNALED;
end;

{ Called by Setup before any file is installed. Returning a non-empty string
  aborts the install. The in-app updater starts this installer with
  /WAITPID=<its own pid> and then exits through its normal shutdown path. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  LauncherPid: DWORD;
begin
  Result := '';
  NeedsRestart := False;
  LauncherPid := StrToIntDef(ExpandConstant('{param:WAITPID|}'), 0);
  if (LauncherPid <> 0) and not WaitForPidToExit(LauncherPid, SELF_UPDATE_WAIT_MS) then
    Result := CustomMessage('WaitForExitFailed');
end;

{ Silent self-upgrade relaunch is opt-in: only /RELAUNCH=1 starts the new app. }
function RelaunchRequested: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

{ True only when ImagePath lives inside the install directory. }
function IsInstalledImage(const ImagePath: String): Boolean;
var
  AppDir: String;
begin
  AppDir := AddBackslash(ExpandConstant('{app}'));
  Result := Pos(Lowercase(AppDir), Lowercase(ImagePath)) = 1;
end;

{ UNINSTALL POLICY: terminate, do not ask. Inno's own uninstaller never calls
  Restart Manager; if the exe is still running DeleteFile fails and the app is
  left behind. Enumerate every process, keep those whose full image path is
  under the app directory (main exe or helper, visible/hidden/hung alike), terminate
  and wait until each process object is signaled. Skip Inno's unins*.exe.
  Return False if any target cannot be proven dead so the uninstall aborts
  before Inno starts deleting files. }
function TerminateInstalledProcesses: Boolean;
var
  Snapshot: DWORD;
  Entry: TProcessEntry32W;
  CurrentPid: DWORD;
  ProcessHandle: THandle;
  ImagePath: String;
  ImageSize: DWORD;
  EntryName: String;
  FileName: String;
  WaitResult: DWORD;
  LastError: DWORD;
  I: Integer;
begin
  Result := True;
  Snapshot := WinCreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
  if Snapshot = INVALID_HANDLE_VALUE then
  begin
    Log('Uninstall cleanup: CreateToolhelp32Snapshot failed.');
    Result := False;
    Exit;
  end;
  CurrentPid := WinGetCurrentProcessId;
  Entry.dwSize := SizeOf(Entry);
  if WinProcess32First(Snapshot, Entry) then
  begin
    repeat
      if (Entry.th32ProcessID <> 0) and (Entry.th32ProcessID <> CurrentPid) then
      begin
        EntryName := '';
        for I := 0 to 259 do
          if Entry.szExeFile[I] <> #0 then
            EntryName := EntryName + Entry.szExeFile[I];
        ProcessHandle := WinOpenProcess(PROCESS_TERMINATE or PROCESS_SYNCHRONIZE or PROCESS_QUERY_LIMITED_INFORMATION, False, Entry.th32ProcessID);
        if ProcessHandle <> 0 then
        begin
          ImagePath := '';
          ImageSize := MAX_EXE_PATH;
          SetLength(ImagePath, MAX_EXE_PATH);
          if WinQueryFullProcessImageName(ProcessHandle, 0, ImagePath, ImageSize) then
          begin
            SetLength(ImagePath, ImageSize);
            FileName := Lowercase(ExtractFileName(ImagePath));
            if (Copy(FileName, 1, 5) <> 'unins') and IsInstalledImage(ImagePath) then
            begin
              Log('Uninstall cleanup: terminating ' + ImagePath);
              WinTerminateProcess(ProcessHandle, 1);
              WaitResult := WinWaitForSingleObject(ProcessHandle, KILL_WAIT_MS);
              if WaitResult <> WAIT_SIGNALED then
              begin
                Log('Uninstall cleanup: process still alive after termination.');
                Result := False;
              end;
            end;
          end
          else if Lowercase(EntryName) = Lowercase('{#MyAppExe}') then
          begin
            Log('Uninstall cleanup: cannot query image path of ' + EntryName);
            Result := False;
          end;
          WinCloseHandle(ProcessHandle);
        end
        else if Lowercase(EntryName) = Lowercase('{#MyAppExe}') then
        begin
          LastError := WinGetLastError;
          if LastError <> ERROR_INVALID_PARAMETER then
          begin
            Log('Uninstall cleanup: cannot open ' + EntryName + ' for termination.');
            Result := False;
          end;
        end;
      end;
    until not WinProcess32Next(Snapshot, Entry);
  end;
  WinCloseHandle(Snapshot);
end;

{ Runs after the user confirms uninstall and before Inno deletes any file.
  Only this app's own Run/StartupApproved values are cleaned; user data is
  never touched here. }
procedure CurUninstallStepChanged(UninstallStep: TUninstallStep);
begin
  if UninstallStep = usUninstall then
  begin
    if not TerminateInstalledProcesses then
      RaiseException(CustomMessage('UninstallKillFailed'));
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#MyAutostartValueName}');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', '{#MyAutostartValueName}');
  end;
end;
