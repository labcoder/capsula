Unicode true
!include "FileFunc.nsh"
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
  ${GetParent} "$INSTDIR" $0
  StrCmp $0 "" failed
  CreateDirectory "$0"
  IfErrors failed
  System::Call 'kernel32::CreateDirectoryW(w "$INSTDIR", p 0) i .r0'
  IfErrors failed
  StrCmp $0 0 unavailable
  SetOutPath "$INSTDIR"
  IfErrors failed
  !insertmacro Payload InstallFile
  IfErrors failed
  WriteUninstaller "$INSTDIR\${UNINSTALL_EXE}"
  IfErrors failed
  FileOpen $0 "$INSTDIR\${INSTALL_RECORD}" w
  IfErrors failed
  FileWriteUTF16LE /BOM $0 ""
  FileClose $0
  IfErrors failed
  WriteINIStr "$INSTDIR\${INSTALL_RECORD}" "Install" "Directory" "$INSTDIR"
  IfErrors failed done
  unavailable:
    MessageBox MB_OK|MB_ICONSTOP "$(InstallDirectoryExists)" /SD IDOK
  failed:
    SetErrorLevel 2
    Abort
  done:
SectionEnd

Section "Uninstall"
  ReadINIStr $0 "$INSTDIR\${INSTALL_RECORD}" "Install" "Directory"
  IfErrors refuse
  System::Call 'kernel32::CompareStringOrdinal(w r0, i -1, w "$INSTDIR", i -1, i 0) i .r1'
  IfErrors refuse
  StrCmp $1 2 0 refuse
  !insertmacro Payload RemoveFile
  IfErrors failed
  Delete "$INSTDIR\${UNINSTALL_EXE}"
  IfErrors failed
  Delete "$INSTDIR\${INSTALL_RECORD}"
  IfErrors failed
  SetOutPath "$TEMP"
  RMDir "$INSTDIR"
  Goto done
  refuse:
    MessageBox MB_OK|MB_ICONSTOP "$(InstallRecordMissing)" /SD IDOK
    SetErrorLevel 2
    Abort
  failed:
    MessageBox MB_OK|MB_ICONSTOP "$(UninstallFilesRemain)" /SD IDOK
    SetErrorLevel 2
    Abort
  done:
SectionEnd
