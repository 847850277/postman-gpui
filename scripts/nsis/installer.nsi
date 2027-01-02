; Based on cargo-packager v0.11.8, crates/packager/src/package/nsis/installer.nsi
; https://github.com/crabnebula-dev/cargo-packager/tree/cargo-packager-v0.11.8
; Copyright 2019-2023 Tauri Programme within The Commons Conservancy
; Copyright 2023 CrabNebula Ltd.
; SPDX-License-Identifier: Apache-2.0 OR MIT
; Postman GPUI adds per-user PATH management for the bundled CLI.

; Set the compression algorithm.
!if "{{compression}}" == ""
  SetCompressor /SOLID lzma
!else
  SetCompressor /SOLID "{{compression}}"
!endif

Unicode true

!include MUI2.nsh
!include WinMessages.nsh
!include FileFunc.nsh
!include x64.nsh
!include WordFunc.nsh
!include "FileAssociation.nsh"
!include "StrFunc.nsh"
!include "StrFunc.nsh"
${StrCase}
${StrLoc}

!define MANUFACTURER "{{manufacturer}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define SHORTDESCRIPTION "{{short_description}}"
!define INSTALLMODE "{{install_mode}}"
!define LICENSE "{{license}}"
!define INSTALLERICON "{{installer_icon}}"
!define SIDEBARIMAGE "{{sidebar_image}}"
!define HEADERIMAGE "{{header_image}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define IDENTIFIER "{{identifier}}"
!define COPYRIGHT "{{copyright}}"
!define OUTFILE "{{out_file}}"
!define ARCH "{{arch}}"
!define PLUGINSPATH "{{additional_plugins_path}}"
!define ALLOWDOWNGRADES "{{allow_downgrades}}"
!define DISPLAYLANGUAGESELECTOR "{{display_language_selector}}"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUPRODUCTKEY "Software\${MANUFACTURER}\${PRODUCTNAME}"
!define UNINSTALLERSIGNCOMMAND "{{uninstaller_sign_cmd}}"
!define ESTIMATEDSIZE "{{estimated_size}}"

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${SHORTDESCRIPTION}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

; Plugins path, currently exists for linux only
!if "${PLUGINSPATH}" != ""
    !addplugindir "${PLUGINSPATH}"
!endif

!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Handle install mode, `perUser`, `perMachine` or `both`
!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel highest
!endif

!if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!endif

!if "${INSTALLMODE}" == "both"
  !define MULTIUSER_MUI
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !if "${ARCH}" == "x64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !else if "${ARCH}" == "arm64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !define MULTIUSER_INSTALLMODEPAGE_SHOWUSERNAME
  !define MULTIUSER_INSTALLMODE_FUNCTION RestorePreviousInstallLocation
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !include MultiUser.nsh
!endif

; installer icon
!if "${INSTALLERICON}" != ""
  !define MUI_ICON "${INSTALLERICON}"
!endif

; installer sidebar image
!if "${SIDEBARIMAGE}" != ""
  !define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBARIMAGE}"
!endif

; installer header image
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
  !define MUI_HEADERIMAGE_BITMAP  "${HEADERIMAGE}"
!endif

; Define registry key to store installer language
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; Installer pages, must be ordered as they appear
; 1. Welcome Page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; 2. License Page (if defined)
!if "${LICENSE}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!endif

; 3. Install mode (if it is set to `both`)
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif


; 4. Custom page to ask user if he wants to reinstall/uninstall
;    only if a previous installtion was detected
Var ReinstallPageCheck
Var PreviousKind
Var PreviousDirectory
Var PreviousCommand
Page custom PageReinstall PageLeaveReinstall
Function PageReinstall
  ; Going back to this page invalidates any previous maintenance choice.
  StrCpy $PreviousKind ""
  StrCpy $R7 ""
  ; Uninstall previous WiX installation if exists.
  ;
  ; A WiX installer stores the isntallation info in registry
  ; using a UUID and so we have to loop through all keys under
  ; `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall`
  ; and check if `DisplayName` and `Publisher` keys match ${PRODUCTNAME} and ${MANUFACTURER}
  ;
  ; This has a potentional issue that there maybe another installation that matches
  ; our ${PRODUCTNAME} and ${MANUFACTURER} but wasn't installed by our WiX installer,
  ; however, this should be fine since the user will have to confirm the uninstallation
  ; and they can chose to abort it if doesn't make sense.
  StrCpy $0 0
  wix_loop:
    EnumRegKey $1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall" $0
    StrCmp $1 "" wix_done ; Exit loop if there is no more keys to loop on
    IntOp $0 $0 + 1
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "DisplayName"
    ReadRegStr $R1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "Publisher"
    StrCmp "$R0$R1" "${PRODUCTNAME}${MANUFACTURER}" 0 wix_loop
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "UninstallString"
    ${StrCase} $R1 $R0 "L"
    ${StrLoc} $R0 $R1 "msiexec" ">"
    StrCmp $R0 0 0 wix_done
    StrCpy $R7 "wix"
    StrCpy $R6 "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1"
    Goto compare_version
  wix_done:

  ; Check if there is an existing installation, if not, abort the reinstall page
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" ""
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${IfThen} "$R0$R1" == "" ${|} Abort ${|}

  ; Compare this installar version with the existing installation
  ; and modify the messages presented to the user accordingly
  compare_version:
  StrCpy $R4 "$(older)"
  ${If} $R7 == "wix"
    ReadRegStr $R0 HKLM "$R6" "DisplayVersion"
  ${Else}
    ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${EndIf}
  ${IfThen} $R0 == "" ${|} StrCpy $R4 "$(unknown)" ${|}

  nsis_tauri_utils::SemverCompare "${VERSION}" $R0
  Pop $R0
  ; Reinstalling the same version
  ${If} $R0 == 0
    StrCpy $R1 "$(alreadyInstalledLong)"
    StrCpy $R2 "$(addOrReinstall)"
    StrCpy $R3 "$(uninstallApp)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(chooseMaintenanceOption)"
    StrCpy $R5 "2"
  ; Upgrading
  ${ElseIf} $R0 == 1
    StrCpy $R1 "$(olderOrUnknownVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
    StrCpy $R5 "1"
  ; Downgrading
  ${ElseIf} $R0 == -1
    StrCpy $R1 "$(newerVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    !if "${ALLOWDOWNGRADES}" == "true"
      StrCpy $R3 "$(dontUninstall)"
    !else
      StrCpy $R3 "$(dontUninstallDowngrade)"
    !endif
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
    StrCpy $R5 "1"
  ${Else}
    Abort
  ${EndIf}

  Call SkipIfPassive

  nsDialogs::Create 1018
  Pop $R4
  ${IfThen} $(^RTL) == 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

  ${NSD_CreateLabel} 0 0 100% 24u $R1
  Pop $R1

  ${NSD_CreateRadioButton} 30u 50u -30u 8u $R2
  Pop $R2
  ${NSD_OnClick} $R2 PageReinstallUpdateSelection

  ${NSD_CreateRadioButton} 30u 70u -30u 8u $R3
  Pop $R3
  ; disable this radio button if downgrading and downgrades are disabled
  !if "${ALLOWDOWNGRADES}" == "false"
    ${IfThen} $R0 == -1 ${|} EnableWindow $R3 0 ${|}
  !endif
  ${NSD_OnClick} $R3 PageReinstallUpdateSelection

  ; Check the first radio button if this the first time
  ; we enter this page or if the second button wasn't
  ; selected the last time we were on this page
  ${If} $ReinstallPageCheck != 2
    SendMessage $R2 ${BM_SETCHECK} ${BST_CHECKED} 0
  ${Else}
    SendMessage $R3 ${BM_SETCHECK} ${BST_CHECKED} 0
  ${EndIf}

  ${NSD_SetFocus} $R2
  nsDialogs::Show
FunctionEnd
Function PageReinstallUpdateSelection
  ${NSD_GetState} $R2 $R1
  ${If} $R1 == ${BST_CHECKED}
    StrCpy $ReinstallPageCheck 1
  ${Else}
    StrCpy $ReinstallPageCheck 2
  ${EndIf}
FunctionEnd
Function PageLeaveReinstall
  ${NSD_GetState} $R2 $R1
  ; During an upgrade only remember the choice. The destination page is next.
  ${If} $R5 == 1
    StrCmp $R1 1 0 reinst_done
  ${Else}
    StrCmp $R1 1 reinst_done
  ${EndIf}
  ${If} $R7 == "wix"
    StrCpy $PreviousKind "wix"
    ReadRegStr $PreviousCommand HKLM "$R6" "UninstallString"
  ${Else}
    StrCpy $PreviousKind "nsis"
    ReadRegStr $PreviousDirectory SHCTX "${MANUPRODUCTKEY}" ""
    StrCmp $PreviousDirectory "" reinst_error
    IfFileExists "$PreviousDirectory\uninstall.exe" 0 reinst_error
  ${EndIf}
  ; The same-version "Uninstall" button requests a standalone removal.
  StrCmp $R5 2 0 reinst_done
  Call RemovePreviousInstallation
  IfErrors reinst_error
  Quit
  reinst_error:
    StrCpy $PreviousKind ""
    MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
    Abort
  reinst_done:
FunctionEnd

Function RemovePreviousInstallation
  HideWindow
  ClearErrors
  ${If} $PreviousKind == "wix"
    ExecWait '$PreviousCommand' $0
  ${Else}
    ExecWait '"$PreviousDirectory\uninstall.exe" /P _?=$PreviousDirectory' $0
  ${EndIf}
  BringToFront
  IfErrors previous_failed
  StrCmp $0 0 0 previous_failed
  ${If} $PreviousKind == "nsis"
    IfFileExists "$PreviousDirectory\${MAINBINARYNAME}.exe" previous_failed
    Delete "$PreviousDirectory\uninstall.exe"
    RMDir "$PreviousDirectory"
  ${EndIf}
  ClearErrors
  Return
  previous_failed:
    SetErrors
FunctionEnd

; 5. Choose install directoy page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_DIRECTORY

; 6. Start menu shortcut page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
Var AppStartMenuFolder
!insertmacro MUI_PAGE_STARTMENU Application $AppStartMenuFolder

; 7. Installation page
!insertmacro MUI_PAGE_INSTFILES

; 8. Finish page
;
; Don't auto jump to finish page after installation page,
; because the installation page has useful info that can be used debug any issues with the installer.
!define MUI_FINISHPAGE_NOAUTOCLOSE
; Use show readme button in the finish page as a button create a desktop shortcut
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateDesktopShortcut
; Show run app after installation.
!define MUI_FINISHPAGE_RUN "$INSTDIR\${MAINBINARYNAME}.exe"
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_FINISH

; Uninstaller Pages
; 1. Confirm uninstall page
{{#if appdata_paths}}
Var DeleteAppDataCheckbox
Var DeleteAppDataCheckboxState
!define /ifndef WS_EX_LAYOUTRTL         0x00400000
!define MUI_PAGE_CUSTOMFUNCTION_SHOW un.ConfirmShow
Function un.ConfirmShow
    FindWindow $1 "#32770" "" $HWNDPARENT ; Find inner dialog
    ${If} $(^RTL) == 1
      System::Call 'USER32::CreateWindowEx(i${__NSD_CheckBox_EXSTYLE}|${WS_EX_LAYOUTRTL},t"${__NSD_CheckBox_CLASS}",t "$(deleteAppData)",i${__NSD_CheckBox_STYLE},i 50,i 100,i 400, i 25,i$1,i0,i0,i0)i.s'
    ${Else}
      System::Call 'USER32::CreateWindowEx(i${__NSD_CheckBox_EXSTYLE},t"${__NSD_CheckBox_CLASS}",t "$(deleteAppData)",i${__NSD_CheckBox_STYLE},i 0,i 100,i 400, i 25,i$1,i0,i0,i0)i.s'
    ${EndIf}
    Pop $DeleteAppDataCheckbox
    SendMessage $HWNDPARENT ${WM_GETFONT} 0 0 $1
    SendMessage $DeleteAppDataCheckbox ${WM_SETFONT} $1 1
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE un.ConfirmLeave
Function un.ConfirmLeave
    SendMessage $DeleteAppDataCheckbox ${BM_GETCHECK} 0 0 $DeleteAppDataCheckboxState
FunctionEnd
{{/if}}
!insertmacro MUI_UNPAGE_CONFIRM

; 2. Uninstalling Page
!insertmacro MUI_UNPAGE_INSTFILES

;Languages
{{#each languages}}
!insertmacro MUI_LANGUAGE "{{this}}"
{{/each}}
!insertmacro MUI_RESERVEFILE_LANGDLL
{{#each language_files}}
  !include "{{this}}"
{{/each}}

!macro SetContext
  !if "${INSTALLMODE}" == "currentUser"
    SetShellVarContext current
  !else if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif

  ${If} ${RunningX64}
    !if "${ARCH}" == "x64"
      SetRegView 64
    !else if "${ARCH}" == "arm64"
      SetRegView 64
    !else
      SetRegView 32
    !endif
  ${EndIf}
!macroend

Var PassiveMode
Function .onInit
  ${GetOptions} $CMDLINE "/P" $PassiveMode
  IfErrors +2 0
    StrCpy $PassiveMode 1

  !if "${DISPLAYLANGUAGESELECTOR}" == "true"
    !insertmacro MUI_LANGDLL_DISPLAY
  !endif

  !insertmacro SetContext

  ${If} $INSTDIR == ""
    ; Set default install location
    !if "${INSTALLMODE}" == "perMachine"
      ${If} ${RunningX64}
        !if "${ARCH}" == "x64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else if "${ARCH}" == "arm64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else
          StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
        !endif
      ${Else}
        StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
      ${EndIf}
    !else if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !endif

    Call RestorePreviousInstallLocation
  ${EndIf}


  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !endif
FunctionEnd


Section EarlyChecks
  ; Abort silent installer if downgrades is disabled
  !if "${ALLOWDOWNGRADES}" == "false"
  IfSilent 0 silent_downgrades_done
    ; If downgrading
    ${If} $R0 == -1
      System::Call 'kernel32::AttachConsole(i -1)i.r0'
      ${If} $0 != 0
        System::Call 'kernel32::GetStdHandle(i -11)i.r0'
        System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
        FileWrite $0 "$(silentDowngrades)"
      ${EndIf}
      Abort
    ${EndIf}
  silent_downgrades_done:
  !endif

SectionEnd

{{#if preinstall_section}}
{{unescape_newlines preinstall_section}}
{{/if}}

!macro CheckIfAppIsRunning
  nsis_tauri_utils::FindProcess "${MAINBINARYNAME}.exe"
  Pop $R0
  ${If} $R0 = 0
      IfSilent kill 0
      ${IfThen} $PassiveMode != 1 ${|} MessageBox MB_OKCANCEL "$(appRunningOkKill)" IDOK kill IDCANCEL cancel ${|}
      kill:
        nsis_tauri_utils::KillProcess "${MAINBINARYNAME}.exe"
        Pop $R0
        Sleep 500
        ${If} $R0 = 0
          Goto app_check_done
        ${Else}
          IfSilent silent ui
          silent:
            System::Call 'kernel32::AttachConsole(i -1)i.r0'
            ${If} $0 != 0
              System::Call 'kernel32::GetStdHandle(i -11)i.r0'
              System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
              FileWrite $0 "$(appRunning)$\n"
            ${EndIf}
            Abort
          ui:
            Abort "$(failedToKillApp)"
        ${EndIf}
      cancel:
        Abort "$(appRunning)"
  ${EndIf}
  app_check_done:
!macroend

; Probe this installation only. A separately installed CLI may also be running.
!macro CheckBundledCli
  cli_retry:
    StrCpy $0 "$INSTDIR\postman-g.exe"
    ; GENERIC_WRITE | DELETE, no sharing, OPEN_EXISTING
    System::Call 'kernel32::CreateFileW(w r0, i 0x40010000, i 0, p 0, i 3, i 128, p 0) p.r1 ?e'
    Pop $2
    ${If} $1 = -1
      StrCmp $2 2 cli_ready ; ERROR_FILE_NOT_FOUND
      StrCmp $2 3 cli_ready ; ERROR_PATH_NOT_FOUND
      IfSilent cli_busy
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Close any CLI or MCP server using $0 and retry (Windows error $2)." IDRETRY cli_retry
      cli_busy:
        DetailPrint "Cannot replace or remove $0 (Windows error $2). Close the bundled CLI or MCP server."
        SetErrorLevel 1
        Abort "Cannot access $0. Close the bundled CLI or MCP server and retry."
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r1)'
  cli_ready:
!macroend

!if "${INSTALLMODE}" == "currentUser"
; The v0.1.8 uninstaller deletes UNINSTKEY even after a move.
!define PATHKEY "${MANUPRODUCTKEY}\UserPath"
Var PathTransaction
Var PathTarget
Var PathAdded
Var PathOrigin ; 0 = ordinary or missing, 1 = reused trailing separator, 2 = empty value
Var PathChanged
Var ActiveInstall

!macro UserPathFunctions PREFIX
; Find normalized directory $8 in the UTF-16 buffer [$3, $4). Return the start
; in $5 (zero if absent) and the following semicolon or terminator in $6.
Function ${PREFIX}FindPathEntry
  StrCpy $5 $3
  StrLen $R0 $8
  IntOp $R0 $R0 * 2
  next_entry:
    System::Call 'shlwapi::StrChrW(p r5, i 59) p.r6'
    ${If} $6 == 0
      StrCpy $6 $4
    ${EndIf}
    ; Compare a slice. Keep quotes, case and trailing slashes in the buffer.
    StrCpy $R3 $5
    IntOp $7 $6 - $5
    ${If} $7 >= 4
      IntOp $9 $6 - 2
      System::Call '*$5(&i2 .r0)'
      System::Call '*$9(&i2 .R4)'
      ${If} $0 == 34
      ${AndIf} $R4 == 34
        IntOp $R3 $R3 + 2
        IntOp $7 $7 - 4
      ${EndIf}
    ${EndIf}
    ${While} $7 > $R0
      IntOp $9 $R3 + $7
      IntOp $9 $9 - 2
      System::Call '*$9(&i2 .r0)'
      ${If} $0 != 92
        ${Break}
      ${EndIf}
      IntOp $7 $7 - 2
    ${EndWhile}
    ${If} $7 == $R0
      IntOp $7 $7 / 2
      System::Call 'kernel32::CompareStringOrdinal(p R3, i r7, w r8, i r7, i 1) i.r0'
      StrCmp $0 2 found_entry ; CSTR_EQUAL
    ${EndIf}
    ${If} $6 != $4
      IntOp $5 $6 + 2
      Goto next_entry
    ${EndIf}
    StrCpy $5 0
  found_entry:
FunctionEnd

Function ${PREFIX}RollbackUserPath
  ${If} $PathTransaction != 0
  ${AndIf} $PathTransaction != ""
    System::Call 'ktmw32::RollbackTransaction(p $PathTransaction)'
    System::Call 'kernel32::CloseHandle(p $PathTransaction)'
    StrCpy $PathTransaction 0
  ${EndIf}
FunctionEnd

; Validate and stage both registry changes before touching the payload. Windows
; makes neither visible until CommitTransaction, and rolls back on process exit.
Function ${PREFIX}PrepareUserPath
  System::Store "s"
  StrCpy $1 0
  StrCpy $3 0
  StrCpy $R2 0
  StrCpy $PathTransaction 0
  StrCpy $PathChanged 0
  StrCpy $ActiveInstall 1
  StrCmp $INSTDIR "" path_error
  StrCpy $8 $INSTDIR
  System::Call 'shlwapi::PathIsRelativeW(w r8) i.r0'
  StrCmp $0 0 0 path_error
  System::Call 'shlwapi::StrChrW(w r8, i 59) p.r0'
  StrCmp $0 0 0 path_error
  ; Resolve without requiring a fresh installation directory to exist yet.
  System::Call 'kernel32::GetFullPathNameW(w r8, i ${NSIS_MAX_STRLEN}, w .r9, p 0) i.r0'
  ${If} $0 = 0
  ${OrIf} $0 >= ${NSIS_MAX_STRLEN}
    Goto path_error
  ${EndIf}
  StrCpy $8 $9
  StrLen $7 $8
  ${While} $7 > 3
    StrCpy $9 $8 1 -1
    ${If} $9 != '\'
      ${Break}
    ${EndIf}
    StrCpy $8 $8 -1
    IntOp $7 $7 - 1
  ${EndWhile}
  StrCmp $8 "" path_error
  System::Call 'kernel32::GetFileAttributesW(w r8) i.r0'
  ${If} $0 <> -1
    IntOp $0 $0 & 0x10 ; FILE_ATTRIBUTE_DIRECTORY
    StrCmp $0 0 path_error
  ${EndIf}
  StrCpy $INSTDIR $8
  StrCpy $PathTarget $8

  ClearErrors
  ReadRegStr $8 HKCU "${PATHKEY}" "PathEntry"
  IfErrors 0 +2
    StrCpy $8 ""
  ReadRegDWORD $PathAdded HKCU "${PATHKEY}" "PathAdded"
  ReadRegDWORD $PathOrigin HKCU "${PATHKEY}" "PathOrigin"
  StrCmp $PathOrigin "" 0 +2
    StrCpy $PathOrigin 0
  !if "${PREFIX}" == "un."
    ; InstallLocation is quoted by NSIS. Only a known different location
    ; protects shared shortcuts and registration from an old uninstaller.
    ClearErrors
    ReadRegStr $9 HKCU "${UNINSTKEY}" "InstallLocation"
    IfErrors 0 +2
      StrCpy $9 ""
    StrCpy $0 $9 1
    StrCpy $7 $9 1 -1
    ${If} $0 == '"'
    ${AndIf} $7 == '"'
      StrCpy $9 $9 -1 1
    ${EndIf}
    StrCmp $9 "" 0 +2
      StrCpy $9 $8
    StrLen $7 $9
    ${While} $7 > 3
      StrCpy $0 $9 1 -1
      ${If} $0 != '\'
        ${Break}
      ${EndIf}
      StrCpy $9 $9 -1
      IntOp $7 $7 - 1
    ${EndWhile}
    ${If} $9 != ""
    ${AndIf} $9 != $PathTarget
      StrCpy $ActiveInstall 0
      Goto path_done
    ${EndIf}
    ; Leave another installation's ownership alone. An incomplete key for
    ; this installation can be deleted without reading or changing PATH.
    ${If} $8 != ""
    ${AndIf} $8 != $PathTarget
      Goto path_done
    ${EndIf}
  !endif

  System::Call 'ktmw32::CreateTransaction(p 0, p 0, i 0, i 0, i 0, i 0, p 0) p.R1'
  IntCmp $R1 -1 path_error
  StrCmp $R1 0 path_error
  StrCpy $PathTransaction $R1
  !if "${PREFIX}" == "un."
    StrCmp $8 "" path_metadata
    StrCmp $PathAdded 1 0 path_metadata
  !endif

  ; HKEY_CURRENT_USER, KEY_QUERY_VALUE | KEY_SET_VALUE. Keep the raw value in
  ; native memory so NSIS_MAX_STRLEN and expansion of %VAR% cannot change it.
  System::Call 'advapi32::RegOpenKeyTransactedW(p 0x80000001, w "Environment", i 0, i 3, *p .r1, p R1, p 0) i.r0'
  ${If} $0 == 2
    !if "${PREFIX}" == "un."
      Goto path_metadata
    !else
      System::Call 'advapi32::RegCreateKeyTransactedW(p 0x80000001, w "Environment", i 0, p 0, i 0, i 3, p 0, *p .r1, p 0, p R1, p 0) i.r0'
    !endif
  ${EndIf}
  StrCmp $0 0 0 path_error

  ; Allow 32767 UTF-16 units, a NUL and a safety terminator. Reject truncated,
  ; odd-sized, embedded-NUL and non-string values without committing anything.
  System::Alloc 65538
  Pop $3
  StrCmp $3 0 path_error
  System::Call 'advapi32::RegQueryValueExW(p r1, w "Path", p 0, *i .r2, p r3, *i 65536 r4) i.r0'
  ${If} $0 == 2
    StrCpy $2 2 ; REG_EXPAND_SZ
    StrCpy $4 0
    StrCpy $PathOrigin 0
  ${Else}
    StrCmp $0 0 0 path_error
    ${If} $2 != 1 ; REG_SZ
    ${AndIf} $2 != 2 ; REG_EXPAND_SZ
      Goto path_error
    ${EndIf}
    IntOp $7 $4 & 1
    StrCmp $7 0 0 path_error
  ${EndIf}
  IntOp $7 $3 + $4
  System::Call '*$7(&i2 0)'
  System::Call 'kernel32::lstrlenW(p r3) i.r7'
  IntOp $7 $7 * 2
  IntOp $9 $4 - $7
  ${If} $9 > 2
    Goto path_error
  ${EndIf}
  ${If} $7 == 0
  ${AndIf} $0 == 0
    StrCpy $PathOrigin 2
  ${EndIf}
  IntOp $4 $3 + $7

  ; Remove just the owned segment on uninstall or relocation. Never consume
  ; a run of semicolons. A final separator borrowed at install belongs to the user.
  ${If} $PathAdded == 1
  ${AndIf} $8 != ""
    Call ${PREFIX}FindPathEntry
    ${If} $5 != 0
      !if "${PREFIX}" == ""
        StrCmp $8 $PathTarget path_done ; Reinstall keeps ownership.
      !endif
      ${If} $6 != $4
        IntOp $6 $6 + 2
      ${ElseIf} $5 != $3
      ${AndIf} $PathOrigin != 1
        IntOp $5 $5 - 2
      ${EndIf}
      IntOp $7 $4 - $6
      IntOp $4 $5 + $7
      IntOp $7 $7 + 2
      System::Call 'kernel32::RtlMoveMemory(p r5, p r6, i r7)'
      StrCpy $PathChanged 1
    ${EndIf}
  ${EndIf}

  !if "${PREFIX}" == ""
    StrCpy $PathAdded 0
    StrCpy $8 $PathTarget
    Call FindPathEntry
    ${If} $5 == 0
      ${If} $4 != $3
        IntOp $7 $4 - 2
        System::Call '*$7(&i2 .r0)'
        ${If} $0 == 59
          StrCpy $PathOrigin 1
        ${Else}
          StrCpy $PathOrigin 0
          System::Call '*$4(&i2 59)'
          IntOp $4 $4 + 2
        ${EndIf}
      ${EndIf}
      ; Measure and copy the same normalized register, including its NUL.
      StrLen $7 $8
      IntOp $9 $7 + 1
      IntOp $7 $7 * 2
      IntOp $0 $4 - $3
      IntOp $0 $0 + $7
      ${If} $0 > 65534
        Goto path_error
      ${EndIf}
      System::Call 'kernel32::lstrcpynW(p r4, w r8, i r9) p.r0'
      StrCmp $0 0 path_error
      IntOp $4 $4 + $7
      StrCpy $PathAdded 1
      StrCpy $PathChanged 1
    ${EndIf}
  !endif

  ${If} $PathChanged == 1
    ${If} $4 == $3
    ${AndIf} $PathOrigin != 2
      System::Call 'advapi32::RegDeleteValueW(p r1, w "Path") i.r0'
    ${Else}
      IntOp $7 $4 - $3
      IntOp $7 $7 + 2 ; include the UTF-16 NUL
      System::Call 'advapi32::RegSetValueExW(p r1, w "Path", i 0, i r2, p r3, i r7) i.r0'
    ${EndIf}
    StrCmp $0 0 0 path_error
  ${EndIf}

  !if "${PREFIX}" == ""
    ; Use the 64-bit view selected by SetContext for the x64 installer.
    System::Call 'advapi32::RegCreateKeyTransactedW(p 0x80000001, w "${PATHKEY}", i 0, p 0, i 0, i 0x103, p 0, *p .R2, p 0, p R1, p 0) i.r0'
    StrCmp $0 0 0 path_error
    StrLen $7 $8
    IntOp $7 $7 + 1
    IntOp $7 $7 * 2
    System::Call 'advapi32::RegSetValueExW(p R2, w "PathEntry", i 0, i 1, w r8, i r7) i.r0'
    StrCmp $0 0 0 path_error
    System::Call 'advapi32::RegSetValueExW(p R2, w "PathOrigin", i 0, i 4, *i $PathOrigin, i 4) i.r0'
    StrCmp $0 0 0 path_error
    System::Call 'advapi32::RegSetValueExW(p R2, w "PathAdded", i 0, i 4, *i $PathAdded, i 4) i.r0'
  !else
    path_metadata:
    System::Call 'advapi32::RegDeleteKeyTransactedW(p 0x80000001, w "${PATHKEY}", i 0x100, i 0, p R1, p 0) i.r0'
    StrCmp $0 2 path_done ; ERROR_FILE_NOT_FOUND if the entire key is gone
  !endif
  StrCmp $0 0 0 path_error
  Goto path_done

  path_error:
    StrCpy $PathChanged "error"
  path_done:
    ${If} $3 != 0
      System::Free $3
    ${EndIf}
    ${If} $1 != 0
      System::Call 'advapi32::RegCloseKey(p r1)'
    ${EndIf}
    ${If} $R2 != 0
      System::Call 'advapi32::RegCloseKey(p R2)'
    ${EndIf}
    System::Store "l"
    ClearErrors
    ${If} $PathChanged == "error"
      Call ${PREFIX}RollbackUserPath
      SetErrorLevel 1
      Abort "Cannot prepare the user PATH. Check the destination, PATH length, registry type and permissions."
    ${EndIf}
FunctionEnd

Function ${PREFIX}CommitUserPath
  StrCmp $PathTransaction 0 path_committed
  System::Call 'ktmw32::CommitTransaction(p $PathTransaction) i.r0'
  ${If} $0 = 0
    DetailPrint "Could not commit the user PATH and its ownership."
    SetErrors
    Return
  ${EndIf}
  System::Call 'kernel32::CloseHandle(p $PathTransaction)'
  StrCpy $PathTransaction 0
  ${If} $PathChanged == 1
    ClearErrors
    SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
    IfErrors 0 path_committed
    DetailPrint "Warning: Could not notify all windows of the PATH change. Sign out and back in if needed."
    ClearErrors
  ${EndIf}
  path_committed:
    ClearErrors
FunctionEnd
!macroend
!insertmacro UserPathFunctions ""
!insertmacro UserPathFunctions "un."
!endif

; A private directory on the same volume lets us rename each file back if
; another executable is locked or the registry transaction cannot commit.
Var BackupDir
Var Extracting
Var RestoreFailed

!macro PayloadFiles ACTION MODE
  ; Stage the CLI first so a later GUI lock exercises partial rollback.
  {{#each binaries}}
    !insertmacro ${ACTION} "{{this}}"
  {{/each}}
  !insertmacro ${ACTION} "${MAINBINARYNAME}.exe"
  !if "${MODE}" == ""
    ; An upgrade can also overwrite the uninstaller and license files.
    !insertmacro ${ACTION} "uninstall.exe"
    {{#each resources}}
      !insertmacro ${ACTION} "{{this}}"
    {{/each}}
  !endif
!macroend

; Check the complete list before moving anything. Recheck each target just
; before its rename in case another process changed it during preflight.
!macro CheckPayloadFile TARGETFILE
  StrCpy $0 "$INSTDIR\${TARGETFILE}"
  System::Call 'kernel32::GetFileAttributesW(w r0) i.r1 ?e'
  Pop $2
  ${If} $1 = -1
    ${If} $2 != 2 ; ERROR_FILE_NOT_FOUND
    ${AndIf} $2 != 3 ; ERROR_PATH_NOT_FOUND
      Goto invalid_payload
    ${EndIf}
  ${Else}
    IntOp $2 $1 & 0x10 ; FILE_ATTRIBUTE_DIRECTORY
    StrCmp $2 0 0 invalid_payload
  ${EndIf}
!macroend

!macro StageFile ITEM
  !insertmacro CheckPayloadFile "${ITEM}"
  ${If} $1 <> -1
    ClearErrors
    Rename "$INSTDIR\${ITEM}" "$BackupDir\${ITEM}"
    IfErrors stage_failed
  ${EndIf}
!macroend

!macro RestoreFile ITEM
  ; During partial staging the original may still be in place. Only remove
  ; newly extracted files after all originals have been moved successfully.
  ${If} $Extracting == 1
    Delete "$INSTDIR\${ITEM}"
    IfFileExists "$INSTDIR\${ITEM}" 0 +2
      StrCpy $RestoreFailed 1
  ${EndIf}
  ${If} ${FileExists} "$BackupDir\${ITEM}"
    ClearErrors
    Rename "$BackupDir\${ITEM}" "$INSTDIR\${ITEM}"
    IfErrors 0 +2
      StrCpy $RestoreFailed 1
  ${EndIf}
!macroend

!macro DiscardFile ITEM
  StrCpy $0 "$BackupDir\${ITEM}"
  ${If} ${FileExists} "$0"
    ClearErrors
    Delete "$0"
    IfErrors discard_failed
    IfFileExists "$0" discard_failed
  ${EndIf}
!macroend

!macro PayloadFunctions PREFIX
Function ${PREFIX}CheckPayload
  !insertmacro PayloadFiles CheckPayloadFile "${PREFIX}"
  Return
  invalid_payload:
    SetErrorLevel 1
    Abort "Expected a file at $0. Check for a directory with that name or insufficient permissions."
FunctionEnd

Function ${PREFIX}StagePayload
  StrCpy $BackupDir ""
  StrCpy $Extracting 0
  System::Call 'kernel32::GetCurrentProcessId() i.r0'
  StrCpy $0 "$INSTDIR\.postman-gpui-backup-$0"
  ; CreateDirectoryW fails on a collision. Never reuse someone else's backup.
  System::Call 'kernel32::CreateDirectoryW(w r0, p 0) i.r1'
  StrCmp $1 0 stage_failed
  StrCpy $BackupDir $0
  !if "${PREFIX}" == ""
    {{#each resources_dirs}}
      ClearErrors
      CreateDirectory "$BackupDir\\{{this}}"
      IfErrors stage_failed
    {{/each}}
  !endif
  !insertmacro PayloadFiles StageFile "${PREFIX}"
  ClearErrors
  Return
  invalid_payload:
    DetailPrint "Cannot stage $0. Check for a directory with that name or insufficient permissions."
  stage_failed:
    SetErrors
FunctionEnd

Function ${PREFIX}RemoveBackupDir
  !if "${PREFIX}" == ""
    {{#each resources_dirs}}
      StrCpy $0 "$BackupDir\\{{this}}"
      ${If} ${FileExists} "$0\*.*"
        ClearErrors
        RMDir "$0"
        IfErrors remove_failed
      ${EndIf}
    {{/each}}
  !endif
  StrCpy $0 $BackupDir
  ClearErrors
  RMDir "$0"
  IfErrors remove_failed
  IfFileExists "$0\*.*" remove_failed
  StrCpy $BackupDir ""
  Return
  remove_failed:
    DetailPrint "Cannot remove backup directory $0."
    SetErrors
FunctionEnd

Function ${PREFIX}RestorePayload
  StrCmp $BackupDir "" restore_done
  StrCpy $RestoreFailed 0
  !insertmacro PayloadFiles RestoreFile "${PREFIX}"
  StrCpy $Extracting 0
  ${If} $RestoreFailed == 1
    DetailPrint "Could not restore every file. Remaining originals are in $BackupDir."
    MessageBox MB_OK|MB_ICONSTOP "Some files could not be restored. Check $BackupDir." /SD IDOK
  ${Else}
    Call ${PREFIX}RemoveBackupDir
    IfErrors 0 restore_done
    MessageBox MB_OK|MB_ICONSTOP "Files restored, but the backup directory could not be removed. Check $BackupDir." /SD IDOK
  ${EndIf}
  restore_done:
FunctionEnd

Function ${PREFIX}DiscardPayload
  discard_retry:
  !insertmacro PayloadFiles DiscardFile "${PREFIX}"
  Call ${PREFIX}RemoveBackupDir
  IfErrors discard_failed
  Return
  discard_failed:
    DetailPrint "Cannot delete $0. Check remaining files in $BackupDir."
    MessageBox MB_RETRYCANCEL|MB_ICONSTOP "Cannot delete $0. Close any application using it and retry. Remaining backups are in $BackupDir." /SD IDCANCEL IDRETRY discard_retry
    SetErrors
FunctionEnd
!macroend
!insertmacro PayloadFunctions ""
!insertmacro PayloadFunctions "un."

; Decompression and disk write errors can stop File before IfErrors executes.
; Never undo a committed installation if deleting backups fails.
Function .onInstFailed
  StrCmp $Extracting 1 0 done
  !if "${INSTALLMODE}" == "currentUser"
    Call RollbackUserPath
  !endif
  Call RestorePayload
  done:
FunctionEnd

Section Install
  Call CheckPayload
  !insertmacro CheckBundledCli
  !if "${INSTALLMODE}" == "currentUser"
    Call PrepareUserPath
  !endif

  ; The previous uninstaller needs its real files and may transact on the
  ; same registry keys. Release the preflight transaction, then read the
  ; resulting PATH afresh only after the requested removal has succeeded.
  ${If} $PreviousKind != ""
    !if "${INSTALLMODE}" == "currentUser"
      Call RollbackUserPath
    !endif
    Call RemovePreviousInstallation
    IfErrors 0 previous_removed
      SetErrorLevel 1
      Abort "$(unableToUninstall)"
    previous_removed:
    Call CheckPayload
    !if "${INSTALLMODE}" == "currentUser"
      Call PrepareUserPath
    !endif
  ${EndIf}

  !insertmacro CheckIfAppIsRunning
  ClearErrors
  SetOutPath $INSTDIR
  IfErrors install_failed
  Call StagePayload
  IfErrors install_failed
  StrCpy $Extracting 1

  ; "try" reports a skipped overwrite through the error flag, even with /S.
  SetOverwrite try
  ClearErrors
  File "${MAINBINARYSRCPATH}"
  IfErrors install_failed
  IfFileExists "$INSTDIR\${MAINBINARYNAME}.exe" 0 install_failed

  ; Create resources directory structure
  {{#each resources_dirs}}
    ClearErrors
    CreateDirectory "$INSTDIR\\{{this}}"
    IfErrors install_failed
  {{/each}}

  ; Copy resources
  {{#each resources}}
    ClearErrors
    File /a "/oname={{this}}" "{{@key}}"
    IfErrors install_failed
  {{/each}}

  ; Copy external binaries
  {{#each binaries}}
    ClearErrors
    File /a "/oname={{this}}" "{{@key}}"
    IfErrors install_failed
  {{/each}}
  SetOverwrite on
  IfFileExists "$INSTDIR\postman-g.exe" 0 install_failed

  ; Create uninstaller
  ClearErrors
  WriteUninstaller "$INSTDIR\uninstall.exe"
  IfErrors install_failed

  !if "${INSTALLMODE}" == "currentUser"
    Call CommitUserPath
    IfErrors install_failed
  !endif

  StrCpy $Extracting 0

  ; Create file associations
  {{#each file_associations as |association| ~}}
    {{#each association.extensions as |ext| ~}}
       !insertmacro APP_ASSOCIATE "{{ext}}" "{{or association.name ext}}" "{{association-description association.description ext}}" "$INSTDIR\${MAINBINARYNAME}.exe,0" "Open with ${PRODUCTNAME}" "$INSTDIR\${MAINBINARYNAME}.exe $\"%1$\""
    {{/each}}
  {{/each}}

  ; Register deep links
  {{#each deep_link_protocols as |protocol| ~}}
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "URL Protocol" ""
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "" "URL:${BUNDLEID} protocol"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  {{/each}}

  ; Save $INSTDIR in registry for future installations
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  !if "${INSTALLMODE}" == "both"
    ; Save install mode to be selected by default for the next installation such as updating
    ; or when uninstalling
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif

  ; Registry information for add/remove programs
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "${ESTIMATEDSIZE}"

  ; Create start menu shortcut (GUI)
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call CreateStartMenuShortcut
  !insertmacro MUI_STARTMENU_WRITE_END

  ; Create shortcuts for silent and passive installers, which
  ; can be disabled by passing `/NS` flag
  ; GUI installer has buttons for users to control creating them
  IfSilent check_ns_flag 0
  ${IfThen} $PassiveMode == 1 ${|} Goto check_ns_flag ${|}
  Goto shortcuts_done
  check_ns_flag:
    ${GetOptions} $CMDLINE "/NS" $R0
    IfErrors 0 shortcuts_done
      Call CreateDesktopShortcut
      Call CreateStartMenuShortcut
  shortcuts_done:

  ; Keep the committed version registered even if its backups are locked.
  Call DiscardPayload
  IfErrors 0 backups_removed
    SetErrorLevel 1
    Abort "The application was installed, but old files remain in $BackupDir."
  backups_removed:

  ; Auto close this page for passive mode
  ${IfThen} $PassiveMode == 1 ${|} SetAutoClose true ${|}
  Goto install_done
  install_failed:
    !if "${INSTALLMODE}" == "currentUser"
      Call RollbackUserPath
    !endif
    Call RestorePayload
    SetErrorLevel 1
    Abort "Cannot install all files in $INSTDIR. Close Postman GPUI and the bundled CLI or MCP server and retry."
  install_done:
SectionEnd

Function .onInstSuccess
  ; Check for `/R` flag only in silent and passive installers because
  ; GUI installer has a toggle for the user to (re)start the app
  IfSilent check_r_flag 0
  ${IfThen} $PassiveMode == 1 ${|} Goto check_r_flag ${|}
  Goto run_done
  check_r_flag:
    ${GetOptions} $CMDLINE "/R" $R0
    IfErrors run_done 0
      Exec '"$INSTDIR\${MAINBINARYNAME}.exe"'
  run_done:
FunctionEnd

Function un.onInit
  !insertmacro SetContext

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif

  !insertmacro MUI_UNGETLANGUAGE
FunctionEnd

Section Uninstall
  Call un.CheckPayload
  !insertmacro CheckBundledCli
  !if "${INSTALLMODE}" == "currentUser"
    Call un.PrepareUserPath
  !endif
  !insertmacro CheckIfAppIsRunning

  Call un.StagePayload
  IfErrors uninstall_failed
  !if "${INSTALLMODE}" == "currentUser"
    Call un.CommitUserPath
    IfErrors uninstall_failed
  !endif
  Call un.DiscardPayload
  IfErrors 0 backups_removed
    ; PATH is already committed. Keep the uninstaller and registration
    ; available and report the exact location of the remaining files.
    SetErrorLevel 1
    Abort "Uninstall incomplete. Remove remaining files in $BackupDir and retry."
  backups_removed:

  ; Delete resources
  {{#each resources}}
    Delete "$INSTDIR\\{{this}}"
  {{/each}}

  ; Delete app associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
      !insertmacro APP_UNASSOCIATE "{{ext}}" "{{or association.name ext}}"
    {{/each}}
  {{/each}}

  ; Delete deep links
  {{#each deep_link_protocols as |protocol| ~}}
    ReadRegStr $R7 SHCTX "Software\Classes\\{{protocol}}\shell\open\command" ""
    !if $R7 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
      DeleteRegKey SHCTX "Software\Classes\\{{protocol}}"
    !endif
  {{/each}}

  ; Delete uninstaller
  Delete "$INSTDIR\uninstall.exe"

  {{#each resources_dirs}}
  RMDir /REBOOTOK "$INSTDIR\\{{this}}"
  {{/each}}
  RMDir "$INSTDIR"

  ; An old uninstaller must not unregister a newer installation elsewhere.
  !if "${INSTALLMODE}" == "currentUser"
    StrCmp $ActiveInstall 1 0 unregister_done
  !endif

  ; Remove start menu shortcut
  !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
  Delete "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
  RMDir "$SMPROGRAMS\$AppStartMenuFolder"

  ; Remove desktop shortcuts
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"

  ; Remove registry information for add/remove programs
  !if "${INSTALLMODE}" == "both"
    DeleteRegKey SHCTX "${UNINSTKEY}"
  !else if "${INSTALLMODE}" == "perMachine"
    DeleteRegKey HKLM "${UNINSTKEY}"
  !else
    DeleteRegKey HKCU "${UNINSTKEY}"
  !endif

  DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
  !if "${INSTALLMODE}" == "currentUser"
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" ""
    unregister_done:
  !endif

  ; Delete app data
  {{#if appdata_paths}}
  ${If} $DeleteAppDataCheckboxState == 1
      SetShellVarContext current
      {{#each appdata_paths}}
      RmDir /r "{{unescape_dollar_sign this}}"
      {{/each}}
  ${EndIf}
  {{/if}}

  ${GetOptions} $CMDLINE "/P" $R0
  IfErrors +2 0
    SetAutoClose true
  Goto uninstall_done
  uninstall_failed:
    !if "${INSTALLMODE}" == "currentUser"
      Call un.RollbackUserPath
    !endif
    Call un.RestorePayload
    SetErrorLevel 1
    Abort "Cannot remove the executables in $INSTDIR. Close Postman GPUI and the bundled CLI or MCP server and retry."
  uninstall_done:
SectionEnd

Function RestorePreviousInstallLocation
  ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
  StrCmp $4 "" +2 0
    StrCpy $INSTDIR $4
FunctionEnd

Function SkipIfPassive
  ${IfThen} $PassiveMode == 1  ${|} Abort ${|}
FunctionEnd

Function CreateDesktopShortcut
  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  ApplicationID::Set "$DESKTOP\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
FunctionEnd

Function CreateStartMenuShortcut
  CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
  CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  ApplicationID::Set "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
FunctionEnd
