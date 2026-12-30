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
!include "nsDialogs.nsh"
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
!define MUI_WELCOMEPAGE_TEXT "在这台电脑上运行个人智能体，通过浏览器管理模型、任务和记忆。$\r$\n$\r$\n安装包已包含 Node.js 和 Rust 内核。安装仅对当前用户生效，不修改系统 PATH。$\r$\n$\r$\n可以为多个智能体命名，单独配置模型和桌宠。升级时将关闭本安装的托盘并停止普通实例，保留各自的数据。"
!insertmacro MUI_PAGE_WELCOME
Page custom ProfilePage ProfileLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipProfileComponents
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
!define MUI_UNCONFIRMPAGE_TEXT_TOP "仅移除此安装的程序、托盘、快捷方式和登录启动项。Windows 服务和已独立运行的后台实例会继续运行，手机入口也会保留。若要停止远程访问，请先关闭入口或停止实例。配置、凭据、会话、任务和备份保留在原数据目录。"
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "SimpChinese"

Var Previous
Var Stage
Var DesktopChoice
Var LoginChoice
Var ServiceChoice
Var CurrentInstall
Var DataRoot
Var FolderChoice
Var FolderBtn
Var FolderLabel
Var FolderClear
Var ProfileAction
Var ProfileName
Var ProfileInput
Var ProfilePreview
Var ProfileRadio
Var PrimaryRadio
Var ManagerRadio
Var ProfileDesktop
Var ProfileLogin
Var ProfilePet
Var PetChoice
Var NamedDesktop
Var NamedLogin

; The binary is shared. Creating a second profile with the current installer
; does not replace running binaries or modify the primary startup preference.
Function PickFolder
  Pop $0
  nsDialogs::SelectFolderDialog "选择新实例的工作目录" "$FolderChoice"
  Pop $0
  ${If} $0 == error
    Return
  ${EndIf}
  StrLen $1 $0
  ${If} $1 < 4
    MessageBox MB_ICONEXCLAMATION|MB_OK "请使用本机普通文件夹，不能选择磁盘根目录。"
    Return
  ${EndIf}
  StrCpy $1 $0 2
  ${If} $1 == "\\"
    MessageBox MB_ICONEXCLAMATION|MB_OK "请选择本机目录。"
    Return
  ${EndIf}
  StrCpy $FolderChoice $0
  ${NSD_SetText} $FolderLabel "$FolderChoice"
FunctionEnd

Function DefaultFolder
  Pop $0
  StrCpy $FolderChoice ""
  ${NSD_SetText} $FolderLabel "工作目录 · 使用实例默认目录"
FunctionEnd

Function OnProfileChange
  Pop $0
  ${NSD_GetText} $ProfileInput $ProfileName
  ${NSD_GetState} $ProfileRadio $1
  EnableWindow $ProfileInput $1
  EnableWindow $ProfileDesktop $1
  EnableWindow $ProfileLogin $1
  ${If} $1 == ${BST_CHECKED}
    ${NSD_SetText} $ProfilePreview "$DataRoot\instances\$ProfileName"
  ${Else}
    ${NSD_SetText} $ProfilePreview "默认实例保留原目录。所有实例共享主程序，单独保存配置和记忆。"
  ${EndIf}
  ${NSD_GetState} $PrimaryRadio $2
  ${If} $2 == ${BST_CHECKED}
    ${NSD_Uncheck} $ProfilePet
  ${EndIf}
  IntOp $2 $2 | $1
  EnableWindow $ProfilePet $2
  ${If} $1 == ${BST_CHECKED}
    EnableWindow $FolderBtn 1
    EnableWindow $FolderClear 1
  ${ElseIf} ${FileExists} "$DataRoot\config.json"
    EnableWindow $FolderBtn 0
    EnableWindow $FolderClear 0
    ${NSD_SetText} $FolderLabel "工作目录 · 保留原有配置"
    Return
  ${Else}
    EnableWindow $FolderBtn 1
    EnableWindow $FolderClear 1
  ${EndIf}
  ${If} $FolderChoice == ""
    ${NSD_SetText} $FolderLabel "工作目录 · 使用实例默认目录"
  ${Else}
    ${NSD_SetText} $FolderLabel "$FolderChoice"
  ${EndIf}
FunctionEnd

Function ProfilePage
  !insertmacro MUI_HEADER_TEXT "设置智能体" "为新智能体命名，或管理已有实例。"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateRadioButton} 0 0 100% 14u "新建命名智能体"
  Pop $ProfileRadio
  ${NSD_CreateText} 12u 16u 94% 14u "$ProfileName"
  Pop $ProfileInput
  SendMessage $ProfileInput ${EM_LIMITTEXT} 32 0
  ${NSD_CreateLabel} 12u 34u 94% 22u ""
  Pop $ProfilePreview
  ${NSD_CreateCheckbox} 12u 57u 130u 14u "创建桌面快捷方式"
  Pop $ProfileDesktop
  ${NSD_SetState} $ProfileDesktop $NamedDesktop
  ${NSD_CreateCheckbox} 144u 57u 144u 14u "登录时自动启动"
  Pop $ProfileLogin
  ${NSD_SetState} $ProfileLogin $NamedLogin
  ${NSD_CreateRadioButton} 0 74u 100% 14u "安装或升级共享程序，使用原有默认实例"
  Pop $PrimaryRadio
  ${NSD_CreateRadioButton} 0 90u 100% 14u "打开管理中心（新建、启停、归档和恢复）"
  Pop $ManagerRadio
  ${If} $CurrentInstall != 1
    ShowWindow $ManagerRadio ${SW_HIDE}
  ${EndIf}
  ${NSD_CreateCheckbox} 0 106u 100% 14u "启用桌宠，点击即可聊天（未选时保留原设置）"
  Pop $ProfilePet
  ${NSD_CreateButton} 0 125u 61u 16u "选择目录…"
  Pop $FolderBtn
  ${NSD_OnClick} $FolderBtn PickFolder
  ${NSD_CreateButton} 64u 125u 40u 16u "默认"
  Pop $FolderClear
  ${NSD_OnClick} $FolderClear DefaultFolder
  ${NSD_CreateLabel} 109u 124u 62% 23u ""
  Pop $FolderLabel
  ${NSD_SetState} $ProfilePet $PetChoice
  ${If} $ProfileAction == "new"
    ${NSD_Check} $ProfileRadio
  ${Else}
    ${NSD_Check} $PrimaryRadio
  ${EndIf}
  ${NSD_OnClick} $ProfileRadio OnProfileChange
  ${NSD_OnClick} $PrimaryRadio OnProfileChange
  ${NSD_OnClick} $ManagerRadio OnProfileChange
  ${NSD_OnChange} $ProfileInput OnProfileChange
  Push 0
  Call OnProfileChange
  nsDialogs::Show
FunctionEnd

Function CreateProfile
  ClearErrors
  ExecWait '"${APP}" --setup-create "$ProfileName" $NamedDesktop $NamedLogin $PetChoice "$FolderChoice"' $0
  ${If} ${Errors}
    StrCpy $0 1
    MessageBox MB_ICONSTOP|MB_OK "无法运行已安装的程序，请检查安装目录。"
  ${EndIf}
FunctionEnd

Function ProfileLeave
  ${NSD_GetState} $ManagerRadio $0
  ${If} $0 == ${BST_CHECKED}
  ${AndIf} $CurrentInstall == 1
    Exec '"$Previous\app\${EXE}" --manager'
    Quit
  ${EndIf}
  ${NSD_GetState} $ProfilePet $PetChoice
  ${NSD_GetState} $ProfileRadio $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $ProfileAction "new"
    ${NSD_GetText} $ProfileInput $ProfileName
    ${NSD_GetState} $ProfileDesktop $NamedDesktop
    ${NSD_GetState} $ProfileLogin $NamedLogin
    ; Neither quote nor backslash can be interpolated into a quoted argument.
    ; The launcher and CLI also validate names before touching the registry.
    StrCpy $0 $ProfileName
    System::Call 'shlwapi::StrChrW(w r0, i 34)p.r1'
    System::Call 'shlwapi::StrChrW(w r0, i 92)p.r2'
    ${If} $1 != 0
    ${OrIf} $2 != 0
    ${OrIf} $ProfileName == ""
    ${OrIf} $ProfileName == "默认"
      MessageBox MB_ICONEXCLAMATION|MB_OK "请输入其他名称，可使用中文、英文字母、数字或下划线。"
      Abort
    ${EndIf}
    ${If} $CurrentInstall == 1
      StrCpy $INSTDIR $Previous
      Call CreateProfile
      ${If} $0 != 0
        Abort
      ${EndIf}
      Exec '"${APP}" --open --instance "$ProfileName"'
      Quit
    ${EndIf}
  ${Else}
    StrCpy $ProfileAction "primary"
  ${EndIf}
FunctionEnd

Function SkipProfileComponents
  ${If} $ProfileAction == "new"
    Abort
  ${EndIf}
FunctionEnd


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
  ; Agent can preview desktop packages but must not replace the desktop handler.
  WriteRegStr HKCU "Software\Classes\OpenCoT.Agent.COT" "" "OpenCoT 应用包"
  WriteRegStr HKCU "Software\Classes\OpenCoT.Agent.COT\DefaultIcon" "" '"${APP}",0'
  WriteRegStr HKCU "Software\Classes\OpenCoT.Agent.COT\shell\open\command" "" '"${APP}" --open-cot "%1"'
  WriteRegStr HKCU "Software\Classes\.cot\OpenWithProgids" "OpenCoT.Agent.COT" ""
  ReadRegStr $0 HKCR ".cot" ""
  ${If} $0 == ""
    WriteRegStr HKCU "Software\Classes\.cot" "" "OpenCoT.Agent.COT"
  ${EndIf}
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  CreateShortCut "$SMPROGRAMS\${LINK}" "${APP}"
  ExecWait '"$INSTDIR\app\node.exe" "$INSTDIR\app\src\runtime-publish.mjs"' $0
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "运行时更新分发未完成。请检查磁盘空间和目录权限后重试。" /SD IDOK
  ${EndIf}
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
  ${If} $ProfileAction == "new"
    Goto desktop_done
  ${EndIf}
  CreateShortCut "$DESKTOP\${LINK}" "${APP}"
  StrCpy $DesktopChoice 1
  desktop_done:
SectionEnd
Section /o "登录后自动启动托盘和普通实例" Login
  ${If} $ProfileAction == "new"
    Goto login_done
  ${EndIf}
  WriteRegStr HKCU "${RUN}" "OpenCoTAgent" '"${APP}" --startup'
  StrCpy $LoginChoice 1
  login_done:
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
  ${If} $ProfileAction == "new"
    Call CreateProfile
    ${If} $0 != 0
      StrCpy $ProfileAction "manage"
      MessageBox MB_ICONEXCLAMATION|MB_OK "主程序已安装。请在智能体管理中心核对创建结果和选项。"
    ${EndIf}
    Goto profile_done
  ${EndIf}
  ${If} $FolderChoice != ""
  ${AndIfNot} ${FileExists} "$DataRoot\config.json"
    ExecWait '"${APP}" --setup-workspace "$FolderChoice"' $0
    ${If} $0 != 0
      MessageBox MB_ICONEXCLAMATION|MB_OK "请在首次配置时重新核对工作目录。"
    ${EndIf}
  ${EndIf}
  ${If} $PetChoice == 1
    ExecWait '"${APP}" --setup-pet' $0
  ${EndIf}
  ${If} $LoginChoice != 1
    !insertmacro RemoveRun
  ${EndIf}
  ReadRegDWORD $0 HKCU "${ARP}" "Desktop"
  ${If} $DesktopChoice != 1
  ${AndIf} $0 == 1
    Delete "$DESKTOP\${LINK}"
  ${EndIf}
  WriteRegDWORD HKCU "${ARP}" "Desktop" $DesktopChoice
  profile_done:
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
  StrCpy $CurrentInstall 0
  StrCpy $ProfileName "小秘书"
  StrCpy $NamedDesktop 1
  StrCpy $NamedLogin 0
  StrCpy $PetChoice 0
  StrCpy $ProfileAction "primary"
  ReadEnvStr $DataRoot "OPENCOT_AGENT_HOME"
  ${If} $DataRoot == ""
    ReadEnvStr $DataRoot "USERPROFILE"
    StrCpy $DataRoot "$DataRoot\.opencot-agent"
  ${EndIf}
  ${If} $Previous != ""
    ReadRegStr $0 HKCU "${ARP}" "DisplayVersion"
    ${If} $0 == "${VERSION}"
    ${AndIf} ${FileExists} "$Previous\app\${EXE}"
      StrCpy $CurrentInstall 1
    ${EndIf}
    ReadRegDWORD $0 HKCU "${ARP}" "Desktop"
    ${If} $0 != 1
      !insertmacro UnselectSection ${Desktop}
    ${EndIf}
    ReadRegStr $0 HKCU "${RUN}" "OpenCoTAgent"
    ${If} $0 == '"$Previous\app\${EXE}" --startup'
      !insertmacro SelectSection ${Login}
    ${EndIf}
  ${Else}
    IfSilent +3
    StrCpy $ProfileAction "new"
    StrCpy $PetChoice 1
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
  ${If} $ProfileAction == "new"
    Exec '"${APP}" --open --instance "$ProfileName"'
  ${ElseIf} $ProfileAction == "manage"
    Exec '"${APP}" --manager'
  ${ElseIf} $ServiceChoice == 1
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
  ${If} $1 != 0
    busy:
    !insertmacro Fail "程序正在使用中，请先停止实例再重试。"
  ${EndIf}
  !insertmacro CheckIdle
  ClearErrors
  ExecWait '"${APP}" --cleanup-links' $1
  IfErrors busy
  ${If} $1 != 0
    Goto busy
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
  ReadRegStr $0 HKCU "Software\Classes\.cot" ""
  ${If} $0 == "OpenCoT.Agent.COT"
    DeleteRegValue HKCU "Software\Classes\.cot" ""
  ${EndIf}
  DeleteRegValue HKCU "Software\Classes\.cot\OpenWithProgids" "OpenCoT.Agent.COT"
  DeleteRegKey HKCU "Software\Classes\OpenCoT.Agent.COT"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  DeleteRegKey HKCU "${ARP}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
