Unicode True

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "WinMessages.nsh"
!include "StrFunc.nsh"

${Using:StrFunc} StrStr
${Using:StrFunc} UnStrStr

Name "Superaligned CLI ${VERSION}"
OutFile "${OUTPUT_FILE}"
InstallDir "$LOCALAPPDATA\Superaligned CLI"
InstallDirRegKey HKCU "Software\Superaligned\CLI" "InstallDir"
RequestExecutionLevel user

!ifdef SIGN_UNINSTALLER_HELPER
  !uninstfinalize '"${SIGN_UNINSTALLER_HELPER}" "%1"' = 0
!endif

!define MUI_ICON "${ICON_PATH}"
!define MUI_UNICON "${ICON_PATH}"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "${HEADER_BMP}"
!define MUI_HEADERIMAGE_UNBITMAP "${HEADER_BMP}"
!define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBAR_BMP}"
!define MUI_ABORTWARNING

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${MSI_VERSION}.0"
VIFileVersion "${MSI_VERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "Superaligned CLI"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "Superaligned S.r.l."
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "Superaligned CLI Installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "Copyright (c) Superaligned S.r.l."

!macro UPDATE_USER_PATH ACTION TARGET_DIR
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  Push $6
  Push $7
  Push $8
  Push $9
  Push $R0
  Push $R1
  Push $R2

  StrCpy $R2 "0"
  StrCpy $4 ""
  IntOp $3 ${NSIS_MAX_STRLEN} * ${NSIS_CHAR_SIZE}

  System::Call 'Advapi32::RegOpenKeyEx(p 0x80000001, t "Environment", i 0, i 0x0001, *p .r0) i .r1'
  ${If} $1 == "0"
    StrCpy $2 "0"
    StrCpy $6 "0"
    System::Call 'Advapi32::RegQueryValueEx(p r0, t "Path", p 0, *i .r6, p 0, *i r2r2) i .r1'
    System::Call 'Advapi32::RegCloseKey(p r0)'
    ${If} $1 == "0"
      ${If} $6 != "1"
      ${AndIf} $6 != "2"
        DetailPrint "Skipping user PATH update because HKCU\Environment\Path has unsupported registry type ($6)."
        StrCpy $R2 "1"
      ${ElseIf} $2 >= $3
        DetailPrint "Skipping user PATH update because HKCU\Environment\Path exceeds ${NSIS_MAX_STRLEN} characters."
        StrCpy $R2 "1"
      ${Else}
        ClearErrors
        ReadRegStr $4 HKCU "Environment" "Path"
        ${If} ${Errors}
          DetailPrint "Skipping user PATH update because HKCU\Environment\Path could not be read."
          StrCpy $R2 "1"
          ClearErrors
        ${EndIf}
      ${EndIf}
    ${ElseIf} $1 != "2"
      DetailPrint "Skipping user PATH update because HKCU\Environment\Path could not be queried (error $1)."
      StrCpy $R2 "1"
    ${EndIf}
  ${ElseIf} $1 != "2"
    DetailPrint "Skipping user PATH update because HKCU\Environment could not be opened (error $1)."
    StrCpy $R2 "1"
  ${EndIf}

  ${If} $R2 == "0"
    StrCpy $3 "${TARGET_DIR}"
    ${Do}
      ${If} $3 == ""
        ${ExitDo}
      ${EndIf}
      StrCpy $R0 $3 "" -1
      ${If} $R0 == "\"
      ${OrIf} $R0 == " "
      ${OrIf} $R0 == "$\t"
        StrCpy $3 $3 -1
      ${Else}
        ${ExitDo}
      ${EndIf}
    ${Loop}
    ${Do}
      ${If} $3 == ""
        ${ExitDo}
      ${EndIf}
      StrCpy $R0 $3 1
      ${If} $R0 == " "
      ${OrIf} $R0 == "$\t"
        StrCpy $3 $3 "" 1
      ${Else}
        ${ExitDo}
      ${EndIf}
    ${Loop}

    StrCpy $5 ""
    StrLen $9 $4
    StrCpy $1 0
    StrCpy $8 0
    ${DoWhile} $8 <= $9
      ${If} $8 < $9
        StrCpy $R0 $4 1 $8
      ${Else}
        StrCpy $R0 ";"
      ${EndIf}
      ${If} $R0 == ";"
        IntOp $R1 $8 - $1
        ${If} $R1 > 0
          StrCpy $6 $4 $R1 $1
          StrCpy $7 $6
          ${Do}
            ${If} $7 == ""
              ${ExitDo}
            ${EndIf}
            StrCpy $R0 $7 "" -1
            ${If} $R0 == "\"
            ${OrIf} $R0 == " "
            ${OrIf} $R0 == "$\t"
              StrCpy $7 $7 -1
            ${Else}
              ${ExitDo}
            ${EndIf}
          ${Loop}
          ${Do}
            ${If} $7 == ""
              ${ExitDo}
            ${EndIf}
            StrCpy $R0 $7 1
            ${If} $R0 == " "
            ${OrIf} $R0 == "$\t"
              StrCpy $7 $7 "" 1
            ${Else}
              ${ExitDo}
            ${EndIf}
          ${Loop}
          ${If} $7 != ""
          ${AndIf} $7 != $3
            ${If} $5 == ""
              StrCpy $5 $6
            ${Else}
              StrCpy $5 "$5;$6"
            ${EndIf}
          ${EndIf}
        ${EndIf}
        IntOp $1 $8 + 1
      ${EndIf}
      IntOp $8 $8 + 1
    ${Loop}

    !if "${ACTION}" == "add"
      ${If} $3 != ""
        ${If} $5 == ""
          StrLen $R0 $3
          ${If} $R0 >= ${NSIS_MAX_STRLEN}
            DetailPrint "Skipping user PATH update because resulting PATH exceeds ${NSIS_MAX_STRLEN} characters."
            StrCpy $R2 "1"
          ${Else}
            StrCpy $5 $3
          ${EndIf}
        ${Else}
          StrLen $R0 $5
          StrLen $R1 $3
          IntOp $R0 $R0 + $R1
          IntOp $R0 $R0 + 1
          ${If} $R0 >= ${NSIS_MAX_STRLEN}
            DetailPrint "Skipping user PATH update because resulting PATH exceeds ${NSIS_MAX_STRLEN} characters."
            StrCpy $R2 "1"
          ${Else}
            StrCpy $5 "$5;$3"
          ${EndIf}
        ${EndIf}
      ${EndIf}
    !endif

    ${If} $R2 == "0"
      ${If} $5 == ""
        DeleteRegValue HKCU "Environment" "Path"
        ClearErrors
      ${Else}
        WriteRegExpandStr HKCU "Environment" "Path" $5
      ${EndIf}
      SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
    ${EndIf}
  ${EndIf}

  Pop $R2
  Pop $R1
  Pop $R0
  Pop $9
  Pop $8
  Pop $7
  Pop $6
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro FIND_LOGIN_ENTRY UN OUT NAME TASK_FILE
  ${If} ${OUT} == ""
    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${NAME}"
    ${${UN}StrStr} ${OUT} "$0" "$INSTDIR\bin\"
  ${EndIf}
  ClearErrors
  FileOpen $0 "$PROFILE\.superaligned\service\${TASK_FILE}" r
  ${IfNot} ${Errors}
    ${Do}
      FileReadUTF16LE $0 $1
      ${If} ${Errors}
        ${ExitDo}
      ${EndIf}
      ${If} ${OUT} == ""
        ${${UN}StrStr} ${OUT} "$1" "$INSTDIR\bin\"
      ${EndIf}
    ${Loop}
    FileClose $0
  ${EndIf}
  ClearErrors
!macroend

!macro FIND_SERVICE UN OUT
  StrCpy ${OUT} ""
  !insertmacro FIND_LOGIN_ENTRY "${UN}" ${OUT} "Superaligned" "server-task.xml"
  !insertmacro FIND_LOGIN_ENTRY "${UN}" ${OUT} "SuperalignedWorker" "worker-task.xml"
!macroend

!macro CLOSE_CLI
  System::Call 'rstrtmgr::RmStartSession(*i .r0, i 0, w .r1) i .r2'
  ${If} $2 == 0
    System::Call 'rstrtmgr::RmRegisterResources(i r0, i 1, *w "$INSTDIR\bin\superaligned.exe", i 0, p 0, i 0, p 0)'
    System::Call 'rstrtmgr::RmRegisterResources(i r0, i 1, *w "$INSTDIR\bin\superaligned-worker.exe", i 0, p 0, i 0, p 0)'
    System::Call 'rstrtmgr::RmRegisterResources(i r0, i 1, *w "$INSTDIR\bin\aclp-hook.exe", i 0, p 0, i 0, p 0)'
    System::Call 'rstrtmgr::RmShutdown(i r0, i 1, p 0)'
    System::Call 'rstrtmgr::RmEndSession(i r0)'
  ${EndIf}
!macroend

Section "Superaligned CLI" SecMain
  SectionIn RO
  !insertmacro FIND_SERVICE "" $R9
  ${IfNot} ${FileExists} "$PROFILE\.superaligned\service\*.pid"
    StrCpy $R9 ""
  ${EndIf}
  ${If} $R9 != ""
    DetailPrint "Stopping the Superaligned service"
    nsExec::Exec '"$INSTDIR\bin\superaligned.exe" service stop'
    Pop $0
  ${EndIf}
  !insertmacro CLOSE_CLI

  SetOutPath "$INSTDIR\bin"
  File "${STAGE_DIR}\superaligned.exe"
  File "${STAGE_DIR}\aclp-hook.exe"
  File "${STAGE_DIR}\superaligned-worker.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  WriteRegStr HKCU "Software\Superaligned\CLI" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "DisplayName" "Superaligned CLI"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "Publisher" "Superaligned S.r.l."
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "URLInfoAbout" "https://superaligned.to"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "HelpLink" "https://superaligned.to/docs"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "DisplayIcon" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI" "NoRepair" 1

  !insertmacro UPDATE_USER_PATH "add" "$INSTDIR\bin"

  ${If} $R9 != ""
    DetailPrint "Starting the Superaligned service"
    nsExec::Exec '"$INSTDIR\bin\superaligned.exe" service start'
    Pop $0
  ${EndIf}
SectionEnd

Section "Uninstall"
  !insertmacro FIND_SERVICE "Un" $R9
  ${If} $R9 != ""
    DetailPrint "Removing the Superaligned service"
    nsExec::Exec '"$INSTDIR\bin\superaligned.exe" service uninstall'
    Pop $0
  ${EndIf}
  !insertmacro CLOSE_CLI

  !insertmacro UPDATE_USER_PATH "remove" "$INSTDIR\bin"

  Delete "$INSTDIR\bin\superaligned.exe"
  Delete "$INSTDIR\bin\aclp-hook.exe"
  Delete "$INSTDIR\bin\superaligned-worker.exe"
  RMDir "$INSTDIR\bin"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned CLI"
  DeleteRegKey HKCU "Software\Superaligned\CLI"
SectionEnd
