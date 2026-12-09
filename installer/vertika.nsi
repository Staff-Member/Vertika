; Vertika installer (NSIS 3). Built by tools/package.sh:
;   makensis -DVERSION=0.1.0 -DEXE=path/to/vertika.exe -DOUT=dist/Vertika-setup.exe installer/vertika.nsi
;
; Installs for the current user only (no administrator prompt), into
; %LOCALAPPDATA%\Programs\Vertika. Uninstalling removes the program but keeps
; the library, downloads and settings in %APPDATA%\vertika.
;
; Vertika's own updater runs it as `setup.exe /S /AUTOUPDATE`: silently, into
; the existing install, keeping the shortcuts and file types as they were,
; waiting for Vertika to finish closing, and starting it again afterwards.
; With /NOSTART as well (an automatic update installed as Vertika quits) it
; doesn't start it again.

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "Sections.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
Var AutoUpdate
Var NoStart
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Vertika"

Name "Vertika"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Vertika"
InstallDirRegKey HKCU "Software\Vertika" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
Icon "../assets/vertika.ico"
UninstallIcon "../assets/vertika.ico"

!define MUI_ICON "../assets/vertika.ico"
!define MUI_UNICON "../assets/vertika.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\vertika.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start Vertika"

!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Vertika"
VIAddVersionKey "FileDescription" "Vertika installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT license"

Section "Vertika (required)" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; An open Vertika locks its exe: ask to close it rather than fail.
  StrCpy $1 0
  retry:
  ClearErrors
  File "${EXE}"
  IfErrors 0 copied
    ; An update: Vertika is still closing. Wait for it (up to 30 s).
    StrCmp $AutoUpdate 1 0 ask
      IntOp $1 $1 + 1
      IntCmp $1 60 give_up 0 give_up
      Sleep 500
      Goto retry
      give_up:
      Abort
    ask:
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Vertika is running. Close it, then press Retry." IDRETRY retry
    Abort
  copied:
  File "/oname=README.md" "../README.md"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Vertika.lnk" "$INSTDIR\vertika.exe"
  WriteRegStr HKCU "Software\Vertika" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "Vertika"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Vertika"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\vertika.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Desktop shortcut" SecDesktop
  CreateShortcut "$DESKTOP\Vertika.lnk" "$INSTDIR\vertika.exe"
SectionEnd

Section "Offer Vertika for opening comic archives" SecCbz
  ; Adds Vertika to "Open with" for .cbz, .cbr and .cb7 without taking over the default app.
  WriteRegStr HKCU "Software\Classes\Vertika.cbz" "" "Comic book archive"
  WriteRegStr HKCU "Software\Classes\Vertika.cbz\DefaultIcon" "" "$INSTDIR\vertika.exe,0"
  WriteRegStr HKCU "Software\Classes\Vertika.cbz\shell\open\command" "" '"$INSTDIR\vertika.exe" "%1"'
  WriteRegStr HKCU "Software\Classes\.cbz\OpenWithProgids" "Vertika.cbz" ""
  WriteRegStr HKCU "Software\Classes\.cbr\OpenWithProgids" "Vertika.cbz" ""
  WriteRegStr HKCU "Software\Classes\.cb7\OpenWithProgids" "Vertika.cbz" ""
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Function .onInit
  StrCpy $AutoUpdate 0
  StrCpy $NoStart 0
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/NOSTART" $1
  IfErrors +2
    StrCpy $NoStart 1
  ClearErrors
  ${GetOptions} $0 "/AUTOUPDATE" $1
  IfErrors done
    StrCpy $AutoUpdate 1
    ; The choices made at the first install stay as they are.
    !insertmacro UnselectSection ${SecDesktop}
    !insertmacro UnselectSection ${SecCbz}
  done:
FunctionEnd

Function .onInstSuccess
  StrCmp $AutoUpdate 1 0 done
  StrCmp $NoStart 1 done
    Exec '"$INSTDIR\vertika.exe"'
  done:
FunctionEnd

LangString DESC_Main ${LANG_ENGLISH} "The Vertika program and a Start menu shortcut."
LangString DESC_Desktop ${LANG_ENGLISH} "A Vertika shortcut on the desktop."
LangString DESC_Cbz ${LANG_ENGLISH} "Lists Vertika under Open with for .cbz, .cbr and .cb7 files (your default app stays as it is)."
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} $(DESC_Main)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} $(DESC_Desktop)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCbz} $(DESC_Cbz)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  Delete "$INSTDIR\vertika.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Vertika.lnk"
  Delete "$DESKTOP\Vertika.lnk"
  DeleteRegKey HKCU "Software\Classes\Vertika.cbz"
  DeleteRegValue HKCU "Software\Classes\.cbz\OpenWithProgids" "Vertika.cbz"
  DeleteRegValue HKCU "Software\Classes\.cbr\OpenWithProgids" "Vertika.cbz"
  DeleteRegValue HKCU "Software\Classes\.cb7\OpenWithProgids" "Vertika.cbz"
  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\Vertika"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd
