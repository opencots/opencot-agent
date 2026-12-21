; SPDX-License-Identifier: MIT
Unicode true
RequestExecutionLevel user
SetCompressor zlib
Name "OpenCoT Agent"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\OpenCoT Agent"
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenCoTAgent"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"
!define EXE "OpenCoT Agent.exe"
!define APP "$INSTDIR\app\${EXE}"
!define LINK "OpenCoT Agent.lnk"
InstallDirRegKey HKCU "${ARP}" "InstallLocation"
ShowInstDetails nevershow
ShowUninstDetails nevershow
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "OpenCoT Agent"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "OpenCoT Agent Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "OpenCoT contributors"
BrandingText "OpenCoT Agent   v${VERSION}   ·   Windows x64"
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!include "Sections.nsh"
!include "WordFunc.nsh"
!include "payload.nsh"

!define MUI_ICON "agent.ico"
!define MUI_UNICON "agent.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "panel.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "panel.bmp"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "header.bmp"
!define MUI_HEADERIMAGE_UNBITMAP "header.bmp"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "安装 OpenCoT Agent"
!define MUI_WELCOMEPAGE_TEXT "在这台电脑上运行个人智能体，通过浏览器管理模型、任务和记忆。$\r$\n$\r$\n安装包已包含 Node.js 和 Rust 内核。安装仅对当前用户生效，不修改系统 PATH。$\r$\n$\r$\n更新会关闭托盘并停止此安装启动的普通实例。已有配置和数据会保留。"
!insertmacro MUI_PAGE_WELCOME
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_COMPONENTSPAGE_TEXT_TOP "选择快捷方式和启动方式。首次使用请先在浏览器中配置模型。"
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_DIRECTORYPAGE_TEXT_TOP "请选择当前用户拥有的空文件夹。升级时请保留原安装位置。智能体数据单独保存在用户目录，卸载时会保留。"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "OpenCoT Agent 已安装"
!define MUI_FINISHPAGE_TEXT "双击快捷方式即可打开本机控制台。关闭网页或退出托盘不会停止智能体。$\r$\n$\r$\n如果选了注册 Windows 服务，请勾选下方选项并在配置完成后确认。也可以稍后从托盘注册。"
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION Launch
!define MUI_FINISHPAGE_RUN_TEXT "启动 OpenCoT Agent 并打开控制台"
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE_TEXT_TOP "即将关闭托盘，停止本程序启动的普通实例并移除程序文件。配置、登录凭据、会话、任务和备份仍保留在原数据目录。已注册的 Windows 服务需要先从托盘移除。"
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "SimpChinese"

Var Previous
Var Stage
Var DesktopChoice
Var LoginChoice
Var ServiceChoice

!macro Fail text
  MessageBox MB_ICONSTOP|MB_OK "${text}" /SD IDOK
  SetErrorLevel 1
  Abort
!macroend

!macro CheckDir dir
  System::Call 'kernel32::GetFileAttributesW(w "${dir}")i.r8'
  ${If} $8 != -1
    IntOp $8 $8 & 0x410
    ${If} $8 != 16
      !insertmacro Fail "安装路径含有链接或非目录项，请检查后重试。"
    ${EndIf}
  ${EndIf}
!macroend

; A second profile can keep the same executable mapped after the active
; profile has stopped. Verify write/exclusive access before changing files
; or removing registration. Never terminate an unrelated process.
!macro Probe file
  ${If} ${FileExists} "${file}"
    System::Call 'kernel32::CreateFileW(w "${file}",i 0xC0000000,i 0,p 0,i 3,i 0x80,p 0)p.r6'
    ${If} $6 == -1
      StrCpy $7 1
    ${Else}
      System::Call 'kernel32::CloseHandle(p r6)'
    ${EndIf}
  ${EndIf}
!macroend

!macro CheckIdle
  StrCpy $5 0
  ${Do}
    StrCpy $7 0
    !insertmacro Probe "${APP}"
    !insertmacro Probe "$INSTDIR\app\node.exe"
    !insertmacro Probe "$INSTDIR\app\runtime\opencot-host-core.exe"
    !insertmacro Probe "$INSTDIR\app\runtime\opencot-service.exe"
    ${If} $7 == 0
      ${ExitDo}
    ${EndIf}
    IntOp $5 $5 + 1
    ${If} $5 >= 12
      !insertmacro Fail "程序文件仍在使用中或没有写入权限。请停止使用本安装目录的其他实例，退出对应托盘及命令行控制台，再重试。"
    ${EndIf}
    Sleep 250
  ${Loop}
!macroend

!macro Paths
  !insertmacro CheckDir "$INSTDIR"
  StrCpy $R9 "$INSTDIR\app"
  !insertmacro CheckTree
!macroend

Section "主程序和开始菜单快捷方式" Core
  SectionIn RO
  SetShellVarContext current
  System::Call 'kernel32::GetFullPathNameW(w "$INSTDIR", i ${NSIS_MAX_STRLEN}, w .r2, p 0)i.r3'
  ${If} $3 >= ${NSIS_MAX_STRLEN}
    !insertmacro Fail "安装路径过长。"
  ${EndIf}
  StrCpy $INSTDIR "$2"
  StrLen $0 $INSTDIR
  StrCpy $1 $INSTDIR 2
  ${If} $0 < 4
  ${OrIf} $0 > 170
  ${OrIf} $1 == "\\"
    !insertmacro Fail "请选择本机磁盘上的专用程序目录，路径最多 170 个字符。"
  ${EndIf}
  !insertmacro Paths
  ReadRegStr $0 HKCU "${RUN}" "OpenCoTAgent"
  ${If} $0 != ""
  ${AndIf} $0 != '"${APP}" --startup'
    !insertmacro Fail "已有其他程序使用同名登录启动项，未进行更改。"
  ${EndIf}
  ${If} $Previous != ""
    ${If} $INSTDIR != $Previous
    ${OrIfNot} ${FileExists} "${APP}"
    ${OrIfNot} ${FileExists} "$INSTDIR\Uninstall.exe"
      !insertmacro Fail "升级时请使用原安装目录。如需迁移，请先卸载原程序。"
    ${EndIf}
    ReadRegStr $1 HKCU "${ARP}" "DisplayVersion"
    ${VersionCompare} "$1" "${VERSION}" $2
    ${If} $2 == 1
      !insertmacro Fail "当前安装的版本更高，已取消覆盖。"
    ${EndIf}
  ${Else}
    ${If} ${FileExists} "$INSTDIR\*.*"
      FindFirst $0 $1 "$INSTDIR\*.*"
      ${DoWhile} $1 != ""
        ${If} $1 != "."
        ${AndIf} $1 != ".."
          FindClose $0
          !insertmacro Fail "此文件夹不为空。请选择新的空目录，请勿使用数据目录。"
        ${EndIf}
        FindNext $0 $1
      ${Loop}
      FindClose $0
    ${EndIf}
    ${If} ${FileExists} "$SMPROGRAMS\${LINK}"
    ${OrIf} ${FileExists} "$DESKTOP\${LINK}"
      !insertmacro Fail "已有同名快捷方式。请先检查并重命名，避免覆盖。"
    ${EndIf}
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\incoming"
  ${OrIf} ${FileExists} "$INSTDIR\previous"
  ${OrIf} ${FileExists} "$INSTDIR\Uninstall.new"
    !insertmacro Fail "安装目录存在上次未清理的文件。请检查 incoming、previous 和 Uninstall.new。"
  ${EndIf}
  ClearErrors
  CreateDirectory "$INSTDIR"
  IfErrors failed
  System::Call 'kernel32::CreateDirectoryW(w "$INSTDIR\incoming", p 0)i.r0'
  ${If} $0 == 0
    Goto failed
  ${EndIf}
  StrCpy $Stage "$INSTDIR\incoming"
  ClearErrors
  SetOutPath "$Stage"
  IfErrors failed
  SetOverwrite off
  File /r "payload\*.*"
  IfErrors failed
  SetOutPath "$INSTDIR"
  SetOverwrite on
  WriteUninstaller "$INSTDIR\Uninstall.new"
  IfErrors failed
  ${If} $Previous != ""
    ClearErrors
    ExecWait '"${APP}" --prepare-update' $1
    IfErrors failed
    ${If} $1 != 0
      Goto failed
    ${EndIf}
    !insertmacro CheckIdle
    Rename "$INSTDIR\app" "$INSTDIR\previous"
    IfErrors failed
    Rename "$INSTDIR\Uninstall.exe" "$INSTDIR\previous\Uninstall.old"
    IfErrors revert
  ${EndIf}
  Rename "$Stage" "$INSTDIR\app"
  IfErrors revert
  Rename "$INSTDIR\Uninstall.new" "$INSTDIR\Uninstall.exe"
  ${If} ${Errors}
    Rename "$INSTDIR\app" "$Stage"
    Goto revert
  ${EndIf}
  StrCpy $Stage ""
  SetOutPath "$INSTDIR\app"
  WriteRegStr HKCU "${ARP}" "DisplayName" "OpenCoT Agent"
  WriteRegStr HKCU "${ARP}" "Publisher" "OpenCoT"
  WriteRegStr HKCU "${ARP}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ARP}" "DisplayIcon" '"${APP}",0'
  WriteRegStr HKCU "${ARP}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${ARP}" "URLInfoAbout" "https://github.com/opencots/opencot-agent"
  WriteRegDWORD HKCU "${ARP}" "NoModify" 1
  WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
  CreateShortCut "$SMPROGRAMS\${LINK}" "${APP}"
  ${If} $Previous != ""
    StrCpy $R9 "$INSTDIR\previous"
    Delete "$R9\Uninstall.old"
    !insertmacro CleanTree
  ${EndIf}
  Goto done
  revert:
    ${If} $Previous != ""
      Rename "$INSTDIR\previous\Uninstall.old" "$INSTDIR\Uninstall.exe"
      Rename "$INSTDIR\previous" "$INSTDIR\app"
    ${EndIf}
  failed:
    !insertmacro Fail "未能更新程序，请关闭正在使用程序文件的窗口，检查目录权限和磁盘空间后重试。"
  done:
SectionEnd

Section "创建桌面快捷方式" Desktop
  CreateShortCut "$DESKTOP\${LINK}" "${APP}"
  StrCpy $DesktopChoice 1
SectionEnd
Section /o "登录后自动启动托盘和普通实例" Login
  WriteRegStr HKCU "${RUN}" "OpenCoTAgent" '"${APP}" --startup'
  StrCpy $LoginChoice 1
SectionEnd
Section /o "首次启动时注册 Windows 系统服务" Service
  StrCpy $ServiceChoice 1
SectionEnd

!macro RemoveRun
  ReadRegStr $0 HKCU "${RUN}" "OpenCoTAgent"
  ${If} $0 == '"${APP}" --startup'
    DeleteRegValue HKCU "${RUN}" "OpenCoTAgent"
  ${EndIf}
!macroend

Section -Finish
  ${If} $LoginChoice != 1
    !insertmacro RemoveRun
  ${EndIf}
  ReadRegDWORD $0 HKCU "${ARP}" "Desktop"
  ${If} $DesktopChoice != 1
  ${AndIf} $0 == 1
    Delete "$DESKTOP\${LINK}"
  ${EndIf}
  WriteRegDWORD HKCU "${ARP}" "Desktop" $DesktopChoice
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${Core} "自带 Node.js 和 Rust 内核。通过系统默认浏览器管理本机实例。"
  !insertmacro MUI_DESCRIPTION_TEXT ${Desktop} "在当前用户桌面创建 OpenCoT Agent 图标。"
  !insertmacro MUI_DESCRIPTION_TEXT ${Login} "登录后显示托盘。普通实例如已配置会自动启动，系统服务按自身的启动方式运行。"
  !insertmacro MUI_DESCRIPTION_TEXT ${Service} "配置模型后另行确认，需要管理员权限。服务开机自启，注销后仍可运行。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Function .onInit
  ${IfNot} ${RunningX64}
    !insertmacro Fail "仅支持 Windows x64。"
  ${EndIf}
  System::Call 'kernel32::CreateMutexW(p 0,i 0,w "Local\OpenCoT.Agent.Setup")p.r0 ?e'
  Pop $1
  ${If} $1 == 183
    !insertmacro Fail "安装程序已在运行。"
  ${EndIf}
  SetRegView 64
  ReadRegDWORD $0 HKLM "SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full" "Release"
  ${If} $0 < 528040
    !insertmacro Fail "请先启用 .NET Framework 4.8 或更高版本。"
  ${EndIf}
  ReadRegStr $Previous HKCU "${ARP}" "InstallLocation"
  StrCpy $DesktopChoice 0
  ${If} $Previous != ""
    ReadRegDWORD $0 HKCU "${ARP}" "Desktop"
    ${If} $0 != 1
      !insertmacro UnselectSection ${Desktop}
    ${EndIf}
    ReadRegStr $0 HKCU "${RUN}" "OpenCoTAgent"
    ${If} $0 == '"$Previous\app\${EXE}" --startup'
      !insertmacro SelectSection ${Login}
    ${EndIf}
  ${EndIf}
FunctionEnd

Function .onInstFailed
  ${If} $Stage != ""
    SetOutPath "$TEMP"
    StrCpy $R9 "$Stage"
    !insertmacro CleanTree
    Delete "$INSTDIR\Uninstall.new"
  ${EndIf}
FunctionEnd

Function Launch
  ${If} $ServiceChoice == 1
    Exec '"${APP}" --install-service'
  ${Else}
    Exec '"${APP}"'
  ${EndIf}
FunctionEnd

Function un.onInit
  System::Call 'kernel32::CreateMutexW(p 0,i 0,w "Local\OpenCoT.Agent.Setup")p.r0 ?e'
  Pop $1
  ${If} $1 == 183
    !insertmacro Fail "另一个安装或卸载程序正在运行。"
  ${EndIf}
FunctionEnd

Section "Uninstall"
  SetRegView 64
  SetShellVarContext current
  ReadRegStr $Previous HKCU "${ARP}" "InstallLocation"
  ${If} $Previous != $INSTDIR
  ${OrIfNot} ${FileExists} "${APP}"
    !insertmacro Fail "无法确认程序目录，未移除任何文件。"
  ${EndIf}
  !insertmacro Paths
  ClearErrors
  ExecWait '"${APP}" --prepare-remove' $1
  IfErrors busy
  ${If} $1 == 3
    !insertmacro Fail "该实例已注册 Windows 服务。请重新打开 OpenCoT Agent，在托盘菜单移除 Windows 服务后再次卸载。"
  ${EndIf}
  ${If} $1 != 0
    busy:
    !insertmacro Fail "程序正在使用中，请先停止实例再重试。"
  ${EndIf}
  !insertmacro CheckIdle
  SetOutPath "$TEMP"
  !insertmacro RemoveRun
  ReadRegDWORD $0 HKCU "${ARP}" "Desktop"
  ${If} $0 == 1
    Delete "$DESKTOP\${LINK}"
  ${EndIf}
  Delete "$SMPROGRAMS\${LINK}"
  StrCpy $R9 "$INSTDIR\app"
  !insertmacro CleanTree
  DeleteRegKey HKCU "${ARP}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
