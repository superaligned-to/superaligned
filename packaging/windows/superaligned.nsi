Unicode True

!include "MUI2.nsh"

Name "Superaligned ${VERSION}"
OutFile "${OUTPUT_FILE}"
InstallDir "$LOCALAPPDATA\Superaligned"
InstallDirRegKey HKCU "Software\Superaligned" "InstallDir"
RequestExecutionLevel user

!define MUI_ICON "${ICON_PATH}"
!define MUI_UNICON "${ICON_PATH}"
!define MUI_ABORTWARNING

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Section "Superaligned CLI" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR\bin"
  File "${STAGE_DIR}\superaligned.exe"
  File "${STAGE_DIR}\aclp-hook.exe"
  File "${STAGE_DIR}\superaligned-worker.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  WriteRegStr HKCU "Software\Superaligned" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "DisplayName" "Superaligned"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "Publisher" "Superaligned S.r.l."
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "URLInfoAbout" "https://superaligned.to"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "HelpLink" "https://superaligned.to/docs"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "DisplayIcon" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned" "NoRepair" 1

  System::Call 'Kernel32::SetEnvironmentVariable(t "SA_BINDIR", t "$INSTDIR\bin")'
  nsExec::ExecToStack `powershell -NoProfile -ExecutionPolicy Bypass -Command "$$d = $$env:SA_BINDIR.TrimEnd([char]92); $$cur = [Environment]::GetEnvironmentVariable('Path', 'User'); $$parts = @(); if ($$cur) { $$parts = @($$cur -split ';' | Where-Object { $$_ -and $$_.Trim().TrimEnd([char]92) -ne $$d }) }; [Environment]::SetEnvironmentVariable('Path', ((@($$parts) + $$d) -join ';'), 'User')"`
SectionEnd

Section "Uninstall"
  System::Call 'Kernel32::SetEnvironmentVariable(t "SA_BINDIR", t "$INSTDIR\bin")'
  nsExec::ExecToStack `powershell -NoProfile -ExecutionPolicy Bypass -Command "$$d = $$env:SA_BINDIR.TrimEnd([char]92); $$cur = [Environment]::GetEnvironmentVariable('Path', 'User'); $$parts = @(); if ($$cur) { $$parts = @($$cur -split ';' | Where-Object { $$_ -and $$_.Trim().TrimEnd([char]92) -ne $$d }) }; [Environment]::SetEnvironmentVariable('Path', ($$parts -join ';'), 'User')"`

  Delete "$INSTDIR\bin\superaligned.exe"
  Delete "$INSTDIR\bin\aclp-hook.exe"
  Delete "$INSTDIR\bin\superaligned-worker.exe"
  RMDir "$INSTDIR\bin"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Superaligned"
  DeleteRegKey HKCU "Software\Superaligned"
SectionEnd
