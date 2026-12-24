; Build with scripts/release/package.py; ISCC 6.x is required.
#ifndef AppVersion
  #error AppVersion is required
#endif
#if Copy(AppVersion, 1, 4) != "0.0."
  #error Only 0.0.x Iris packages are authorized
#endif
#ifndef Payload
  #error Payload is required
#endif
#ifndef AppIcon
  #error AppIcon is required
#endif
[Setup]
AppId={{D8B2D853-0F4D-490C-B55E-61F686D0C1E8}
AppName=Iris
AppVersion={#AppVersion}
AppPublisher=Alpenl
DefaultDirName={localappdata}\Programs\Iris
DefaultGroupName=Iris
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#Output}
OutputBaseFilename={#Artifact}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupIconFile={#AppIcon}
UninstallDisplayIcon={app}\iris.exe
#ifdef SignedRelease
SignTool=iris
SignedUninstaller=yes
SignedUninstallerDir={#SignedUninstallerDir}
#endif
LicenseFile={#LicenseFile}
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
[InstallDelete]
Type: files; Name: "{app}\*.dll"
[Files]
Source: "{#Payload}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
[Registry]
Root: HKCU; Subkey: "Software\Iris"; ValueType: string; ValueName: "ThumbnailUninstaller"; ValueData: "{app}"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\Iris.Media"; ValueType: string; ValueData: "Iris media"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Iris.Media\DefaultIcon"; ValueType: string; ValueData: "{app}\iris.exe,0"
Root: HKCU; Subkey: "Software\Classes\Iris.Media\shell\open\command"; ValueType: string; ValueData: """{app}\iris.exe"" ""%1"""
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Iris"; ValueData: "Software\Iris\Capabilities"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Iris"; Flags: uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Iris\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Iris"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iris\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Iris media player"
Root: HKCU; Subkey: "Software\Iris\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: "{app}\iris.exe,0"
#define Extensions "mp4 m4v mkv mov webm avi ts m2ts flv wmv mpg mpeg jpg jpeg png apng webp gif heic heif avif tif tiff bmp dng cr2 nef arw jxl mp3 flac wav m4a aac ogg opus alac aiff wma "
#sub RegisterExtension
Root: HKCU; Subkey: "Software\Classes\.{#Copy(Extensions, 1, Pos(" ", Extensions) - 1)}"; Flags: uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\.{#Copy(Extensions, 1, Pos(" ", Extensions) - 1)}\OpenWithProgids"; ValueType: string; ValueName: "Iris.Media"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Iris\Capabilities\FileAssociations"; ValueType: string; ValueName: ".{#Copy(Extensions, 1, Pos(" ", Extensions) - 1)}"; ValueData: "Iris.Media"
#endsub
#for {0; Len(Extensions) > 0; Extensions = Copy(Extensions, Pos(" ", Extensions) + 1, Len(Extensions))} RegisterExtension
[Icons]
Name: "{group}\Iris"; Filename: "{app}\iris.exe"; WorkingDir: "{app}"; IconFilename: "{app}\iris.exe"; IconIndex: 0
Name: "{userdesktop}\Iris"; Filename: "{app}\iris.exe"; WorkingDir: "{app}"; IconFilename: "{app}\iris.exe"; IconIndex: 0; Tasks: desktopicon
Name: "{userdesktop}\Iris"; Filename: "{app}\iris.exe"; WorkingDir: "{app}"; IconFilename: "{app}\iris.exe"; IconIndex: 0; Check: ShouldRefreshExistingDesktopShortcut
[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked
[Run]
Filename: "{app}\iris-thumbnails.exe"; Parameters: "sync"; Flags: runhidden waituntilterminated
Filename: "{sys}\ie4uinit.exe"; Parameters: "-show"; Flags: runhidden nowait skipifdoesntexist
Filename: "{app}\iris.exe"; Description: "Launch Iris"; Flags: nowait postinstall skipifsilent
[Code]
const
  SHCNE_UPDATEITEM = $00002000;
  SHCNE_ASSOCCHANGED = $08000000;
  SHCNF_IDLIST = $0000;
  SHCNF_PATHW = $0005;
  SHCNF_FLUSH = $1000;
  FILE_WRITE_ATTRIBUTES = $0100;
  FILE_SHARE_ALL = $00000007;
  OPEN_EXISTING = 3;
  INVALID_HANDLE_VALUE = -1;

procedure SHChangeNotifyPath(wEventId: LongInt; uFlags: UINT; dwItem1: String; dwItem2: INT_PTR);
  external 'SHChangeNotify@shell32.dll stdcall delayload';
procedure SHChangeNotifyIdList(wEventId: LongInt; uFlags: UINT; dwItem1, dwItem2: INT_PTR);
  external 'SHChangeNotify@shell32.dll stdcall delayload';
function CreateFileW(lpFileName: String; dwDesiredAccess, dwShareMode: DWORD;
  lpSecurityAttributes: INT_PTR; dwCreationDisposition, dwFlagsAndAttributes: DWORD;
  hTemplateFile: INT_PTR): INT_PTR;
  external 'CreateFileW@kernel32.dll stdcall delayload';
procedure GetSystemTimeAsFileTime(var lpSystemTimeAsFileTime: TFileTime);
  external 'GetSystemTimeAsFileTime@kernel32.dll stdcall delayload';
function SetFileLastWriteTime(hFile: INT_PTR; lpCreationTime, lpLastAccessTime: INT_PTR;
  var lpLastWriteTime: TFileTime): BOOL;
  external 'SetFileTime@kernel32.dll stdcall delayload';
function CloseHandle(hObject: INT_PTR): BOOL;
  external 'CloseHandle@kernel32.dll stdcall delayload';

function ShouldRefreshExistingDesktopShortcut: Boolean;
begin
  Result := (not WizardIsTaskSelected('desktopicon'))
    and FileExists(ExpandConstant('{userdesktop}\Iris.lnk'));
end;

procedure TouchShortcutFile(const FileName: String);
var
  FileHandle: INT_PTR;
  NowTime: TFileTime;
begin
  FileHandle := CreateFileW(
    FileName,
    FILE_WRITE_ATTRIBUTES,
    FILE_SHARE_ALL,
    0,
    OPEN_EXISTING,
    0,
    0
  );
  if (FileHandle <> 0) and (FileHandle <> INVALID_HANDLE_VALUE) then
  begin
    try
      GetSystemTimeAsFileTime(NowTime);
      SetFileLastWriteTime(FileHandle, 0, 0, NowTime);
    finally
      CloseHandle(FileHandle);
    end;
  end;
end;

procedure RefreshShortcutIcon(const FileName: String);
begin
  if FileExists(FileName) then
  begin
    TouchShortcutFile(FileName);
    SHChangeNotifyPath(SHCNE_UPDATEITEM, SHCNF_PATHW or SHCNF_FLUSH, FileName, 0);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ExePath: String;
begin
  if CurStep = ssPostInstall then
  begin
    try
      ExePath := ExpandConstant('{app}\iris.exe');
      if FileExists(ExePath) then
        SHChangeNotifyPath(SHCNE_UPDATEITEM, SHCNF_PATHW or SHCNF_FLUSH, ExePath, 0);
      if not WizardNoIcons then
        RefreshShortcutIcon(ExpandConstant('{group}\Iris.lnk'));
      RefreshShortcutIcon(ExpandConstant('{userdesktop}\Iris.lnk'));
      RefreshShortcutIcon(
        ExpandConstant('{userappdata}\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\Iris.lnk')
      );
      SHChangeNotifyIdList(SHCNE_ASSOCCHANGED, SHCNF_IDLIST or SHCNF_FLUSH, 0, 0);
    except
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Helper: String;
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    Helper := ExpandConstant('{app}\iris-thumbnails.exe');
    if not Exec(Helper, 'disable', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode)
       or (ResultCode <> 0) then
      RaiseException('Could not remove Iris thumbnail registrations. Repair the installation and retry.');
  end;
end;
