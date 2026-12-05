Unicode true
Name "${PRODUCT_NAME}"
OutFile "${SETUP_EXE}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT_NAME}"
RequestExecutionLevel user
SetCompressor /FINAL zlib

Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

LoadLanguageFile "${NSISDIR}\Contrib\Language files\English.nlf"
!include "${__FILEDIR__}\..\..\locales\en\installer.nsh"
DirText "$(InstallDirectoryExists)"
!define UNINSTALL_EXE "Uninstall.exe"
!define INSTALL_RECORD "${PRODUCT_NAME}.install.ini"

!macro Payload operation
  !insertmacro ${operation} "${SHELL_EXE}"
  !insertmacro ${operation} "${BRAIN_EXE}"
  !insertmacro ${operation} "LICENSE"
  !insertmacro ${operation} "third-party.txt"
!macroend

!macro InstallFile name
  File "${name}"
!macroend

!macro RemoveFile name
  Delete "$INSTDIR\${name}"
!macroend

Function .onVerifyInstDir
  IfFileExists "$INSTDIR" 0 valid
    Abort
  valid:
FunctionEnd

Section
  IfFileExists "$INSTDIR" occupied
  SetOutPath "$INSTDIR"
  IfErrors failed
  !insertmacro Payload InstallFile
  IfErrors failed
  WriteUninstaller "$INSTDIR\${UNINSTALL_EXE}"
  IfErrors failed
  WriteINIStr "$INSTDIR\${INSTALL_RECORD}" "Install" "Directory" "$INSTDIR"
  IfErrors failed done
  occupied:
    MessageBox MB_OK|MB_ICONSTOP "$(InstallDirectoryExists)" /SD IDOK
  failed:
    SetErrorLevel 2
    Abort
  done:
SectionEnd

Function un.onInit
  ReadINIStr $0 "$INSTDIR\${INSTALL_RECORD}" "Install" "Directory"
  StrCmp $0 "" refuse
  StrCmp $0 "$INSTDIR" owned
  refuse:
    MessageBox MB_OK|MB_ICONSTOP "$(InstallRecordMissing)" /SD IDOK
    SetErrorLevel 2
    Abort
  owned:
FunctionEnd

Section "Uninstall"
  !insertmacro Payload RemoveFile
  IfErrors failed
  Delete "$INSTDIR\${UNINSTALL_EXE}"
  IfErrors failed
  Delete "$INSTDIR\${INSTALL_RECORD}"
  IfErrors failed
  SetOutPath "$TEMP"
  RMDir "$INSTDIR"
  Goto done
  failed:
    MessageBox MB_OK|MB_ICONSTOP "$(UninstallFilesRemain)" /SD IDOK
    SetErrorLevel 2
    Abort
  done:
SectionEnd
