#ifndef TargetArch
  #define TargetArch "universal"
#endif
#ifndef AppVersion
  #define AppVersion "26_1215_4"
#endif
#ifndef OutputDir
  #define OutputDir "..\release\" + AppVersion
#endif
#ifndef IncludeWebView2Dll
  #define IncludeWebView2Dll "0"
#endif

#if TargetArch == "universal"
  #define OutputName "QuickZhEn-Setup-" + AppVersion + "-Universal"
  #define ArchAllowed "x64compatible arm64"
  #define Arch64Mode "x64compatible arm64"
#elif TargetArch == "x64"
  #define OutputName "QuickZhEn-Setup-" + AppVersion + "-x64"
  #define ArchAllowed "x64compatible"
  #define Arch64Mode "x64compatible"
#elif TargetArch == "arm64"
  #define OutputName "QuickZhEn-Setup-" + AppVersion + "-arm64"
  #define ArchAllowed "arm64"
  #define Arch64Mode "arm64"
#else
  #error "Invalid TargetArch: must be universal, x64, or arm64"
#endif

[Setup]
AppId={{9C8E4A6D-7F2B-4B9E-8C5D-3E1F0A9B8D7E}
AppName=QuickZhEn 快捷雙向中英翻譯
AppVersion={#AppVersion}
AppVerName=QuickZhEn {#AppVersion}
AppPublisher=QuickZhEn
DefaultDirName={localappdata}\Programs\QuickZhEn
PrivilegesRequired=lowest
DisableProgramGroupPage=yes
DisableDirPage=no
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\app.ico
OutputDir={#OutputDir}
OutputBaseFilename={#OutputName}
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#Arch64Mode}

[Languages]
Name: "chinesetraditional"; MessagesFile: "ChineseTraditional.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "登入 Windows 時自動啟動 QuickZhEn（背景常駐系統匣）"; GroupDescription: "系統整合："

[Files]
#if TargetArch == "universal"
Source: "..\dist-arm64\quick-zh-en.exe"; DestDir: "{app}"; Check: IsArm64; Flags: ignoreversion
  #if IncludeWebView2Dll == "1"
Source: "..\dist-arm64\WebView2Loader.dll"; DestDir: "{app}"; Check: IsArm64; Flags: ignoreversion
  #endif
Source: "..\dist\quick-zh-en.exe"; DestDir: "{app}"; Check: not IsArm64; Flags: ignoreversion
  #if IncludeWebView2Dll == "1"
Source: "..\dist\WebView2Loader.dll"; DestDir: "{app}"; Check: not IsArm64; Flags: ignoreversion
  #endif
#elif TargetArch == "x64"
Source: "..\dist\quick-zh-en.exe"; DestDir: "{app}"; Flags: ignoreversion
  #if IncludeWebView2Dll == "1"
Source: "..\dist\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion
  #endif
#elif TargetArch == "arm64"
Source: "..\dist-arm64\quick-zh-en.exe"; DestDir: "{app}"; Flags: ignoreversion
  #if IncludeWebView2Dll == "1"
Source: "..\dist-arm64\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion
  #endif
#endif
Source: "..\assets\app.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "README.txt"; DestDir: "{app}"; Flags: ignoreversion

#if IncludeWebView2Dll == "0"
[InstallDelete]
Type: files; Name: "{app}\WebView2Loader.dll"
#endif

[Icons]
Name: "{autoprograms}\QuickZhEn"; Filename: "{app}\quick-zh-en.exe"; IconFilename: "{app}\app.ico"
Name: "{autodesktop}\QuickZhEn"; Filename: "{app}\quick-zh-en.exe"; Tasks: desktopicon; IconFilename: "{app}\app.ico"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "QuickZhEn"; ValueData: """{app}\quick-zh-en.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\quick-zh-en.exe"; Description: "立即啟動 QuickZhEn（按下 Alt+Space 開始翻譯）"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopRunningApp();
var
  ResultCode: Integer;
begin
  if Exec('taskkill.exe', '/F /IM quick-zh-en.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
  begin
    if ResultCode = 0 then
      Sleep(200);
  end;
end;

function IsWebView2Installed(): Boolean;
var
  Version: String;
begin
  Result := False;
  if RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Trim(Version) <> '') then
  begin
    Result := True;
    Exit;
  end;
  if RegQueryStringValue(HKLM, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Trim(Version) <> '') then
  begin
    Result := True;
    Exit;
  end;
  if IsWin64 and RegQueryStringValue(HKLM64, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Trim(Version) <> '') then
  begin
    Result := True;
    Exit;
  end;
  if IsWin64 and RegQueryStringValue(HKLM64, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Trim(Version) <> '') then
  begin
    Result := True;
    Exit;
  end;
  if RegQueryStringValue(HKCU, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Trim(Version) <> '') then
  begin
    Result := True;
    Exit;
  end;
end;

function InitializeSetup(): Boolean;
begin
  Result := True;
  if (not WizardSilent()) and (not IsWebView2Installed()) then
  begin
    MsgBox(
      '系統尚未偵測到 Microsoft Edge WebView2 Runtime。' + #13#10 + #13#10 +
      'QuickZhEn 需要 WebView2 Runtime 才能顯示翻譯介面。' + #13#10 +
      '您仍可繼續安裝，完成後請至微軟官網下載 Evergreen WebView2 Runtime：' + #13#10 +
      'https://developer.microsoft.com/en-us/microsoft-edge/webview2/',
      mbInformation, MB_OK
    );
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningApp();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningApp();
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  UserDataDir: String;
  LocalDataDir: String;
begin
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent()) then
  begin
    UserDataDir := ExpandConstant('{userappdata}\quick-zh-en');
    LocalDataDir := ExpandConstant('{localappdata}\quick-zh-en');
    if DirExists(UserDataDir) or DirExists(LocalDataDir) then
    begin
      if MsgBox(
        '是否同時移除 QuickZhEn 的使用者設定與快取資料夾？' + #13#10 +
        UserDataDir + #13#10 +
        LocalDataDir,
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2
      ) = IDYES then
      begin
        if DirExists(UserDataDir) then
          DelTree(UserDataDir, True, True, True);
        if DirExists(LocalDataDir) then
          DelTree(LocalDataDir, True, True, True);
      end;
    end;
  end;
end;
