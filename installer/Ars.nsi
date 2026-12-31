Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
; ffmpeg.exe and ffprobe.exe are about 100 MB each and mostly the same inside. They only shrink
; together when the compressor can look back over a whole one.
!ifndef DICT_MB
!define DICT_MB 128
!endif
SetCompressorDictSize ${DICT_MB}
!ifdef RELEASE_CERT
!uninstfinalize '"${SIGN_POWERSHELL}" -NoProfile -NonInteractive -File "${SIGN_SCRIPT}" -CertificateThumbprint "${RELEASE_CERT}" -SignTool "${SIGN_TOOL}" -Files "%1"' = 0
!endif
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!include "Sections.nsh"
!include "WinVer.nsh"
!include "maintenance.nsh"
!ifndef APP_VERSION
!error "Build with installer/build.ps1"
!endif
!define APP_CLSID "{B8A9BDB0-03E4-4F1A-BDEA-28654A8F7DB4}"
Name "Ars"
OutFile "${OUTPUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Ars"
InstallDirRegKey HKCU "Software\Ars" "InstallDir"
BrandingText "Ars ${APP_VERSION}"
VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "Ars"
VIAddVersionKey "FileDescription" "Ars installer"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "Ars contributors"
!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"
!define MUI_ABORTWARNING
Page custom UpdateCreate UpdateLeave
Page custom MaintenanceCreate MaintenanceLeave
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_DIRECTORYPAGE_TEXT_TOP "Choose a dedicated folder for Ars. Click Browse to choose another drive or folder. Repair removes the old app files if you choose a new location."
!define MUI_DIRECTORYPAGE_TEXT_DESTINATION "Installation folder"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\Ars.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Ars"
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE_TEXT_TOP "This removes Ars, its settings, undo history, markers, selection files, shortcuts, and Explorer integration. Your video files are kept."
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Ars requires 64-bit Windows."
    Abort
  ${EndIf}
  SetRegView 64
  SetShellVarContext current
  Call InitializeMaintenance
FunctionEnd
Function un.onInit
  SetRegView 64
  SetShellVarContext current
  !insertmacro PrepareHelper
  SetOutPath "$TEMP"
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/FROMAPP=" $1
  ${IfNot} ${Errors}
    ; Let Ars finish saving and exit before any cleanup can begin.
    System::Call 'kernel32::OpenProcess(i 0x100000, i 0, i r1) p.r2'
    ${If} $2 != 0
      System::Call 'kernel32::WaitForSingleObject(p r2, i 15000) i.r3'
      System::Call 'kernel32::CloseHandle(p r2)'
      ${If} $3 != 0
        MessageBox MB_OK|MB_ICONEXCLAMATION "Ars has not finished closing. Please close it and run uninstall again." /SD IDOK
        SetErrorLevel 1
        Quit
      ${EndIf}
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "Ars" Core
  SectionIn RO
  Call .onVerifyInstDir
  Call RequireClosed
  Call UnregisterModern
  ${If} $ExistingDir != ""
    WriteRegStr HKCU "Software\Ars\InstallLocations" "$ExistingDir" ""
    ${If} $ExistingDir == $INSTDIR
      StrCpy $KeepShellForRepair 1
    ${EndIf}
    Push $ExistingDir
    Call RemoveProgramFiles
    StrCpy $KeepShellForRepair 0
  ${EndIf}
  ${If} $ResetData == 1
    Call CleanData
  ${EndIf}
  SetOverwrite on
  SetOutPath "$INSTDIR"
  File /oname=Ars.exe "${APP_EXE}"
  File /oname=ars-maintenance.exe "${MAINTENANCE_EXE}"
  File /oname=ars-broker.exe "${BROKER_EXE}"
  File "..\LICENSE"
  File "..\README.md"
  File "NSIS-LICENSE.txt"
  SetOutPath "$INSTDIR\ffmpeg"
  File "${FFMPEG_DIR}\ffmpeg.exe"
  File "${FFMPEG_DIR}\ffprobe.exe"
  File "${FFMPEG_DIR}\avcodec-63.dll"
  File "${FFMPEG_DIR}\avdevice-63.dll"
  File "${FFMPEG_DIR}\avfilter-12.dll"
  File "${FFMPEG_DIR}\avformat-63.dll"
  File "${FFMPEG_DIR}\avutil-61.dll"
  File "${FFMPEG_DIR}\swresample-7.dll"
  File "${FFMPEG_DIR}\swscale-10.dll"
  File "${FFMPEG_DIR}\LICENSE.txt"
  SetOutPath "$INSTDIR\plugins"
  File /oname=Ars.aex "${AE_PLUGIN}"
  File /oname=ArsPremiere.prm "${PREMIERE_PLUGIN}"
  File /oname=ArsPremiereEffects.aex "${PREMIERE_EFFECTS}"
  SetOutPath "$INSTDIR\docs"
  ; Notes for whoever works on Ars, not for whoever uses it.
  File /x "compress-and-trim-join.md" "..\docs\*.md"
  SetOutPath "$INSTDIR\docs\licenses"
  File "..\docs\licenses\*.md"
  File /oname=Allo-OFL.txt "..\assets\fonts\allo\OFL.txt"
  File /oname=FFmpeg-GPLv3.txt "${FFMPEG_DIR}\LICENSE.txt"
  SetOutPath "$INSTDIR\assets\screenshots"
  File "..\assets\screenshots\home.png"
  File "..\assets\screenshots\light.png"
  File "..\assets\screenshots\settings.png"
  File "..\assets\screenshots\naming-rules.png"
  File "..\assets\screenshots\player.png"
  File "..\assets\screenshots\linux.png"
  File "..\assets\screenshots\linux-player.png"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "$SMPROGRAMS\Ars"
  CreateShortcut "$SMPROGRAMS\Ars\Ars.lnk" "$INSTDIR\Ars.exe"
  CreateShortcut "$SMPROGRAMS\Ars\Uninstall Ars.lnk" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Ars" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Ars" "BuildId" "${APP_BUILD_ID}"
  DeleteRegValue HKCU "Software\Ars" "ShellDll"
  WriteRegStr HKCU "Software\Ars\InstallLocations" "$INSTDIR" ""
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "DisplayName" "Ars"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "Publisher" "yaboirar"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "DisplayIcon" "$INSTDIR\Ars.exe,0"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "UninstallString" '$\"$INSTDIR\Uninstall.exe$\"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "QuietUninstallString" '$\"$INSTDIR\Uninstall.exe$\" /S'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "URLInfoAbout" "https://github.com/yaboirar/Ars"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "NoRepair" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ars" "EstimatedSize" ${INSTALLED_KB}
SectionEnd

Section -ExplorerIntegration
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; Both menu modes activate the separate broker; no DLL is loaded into Explorer.
!ifdef MODERN_PACKAGE
  SetOutPath "$INSTDIR\Ars.Integration"
  File /oname=Ars.identity.msix "${MODERN_PACKAGE}"
  File /oname=icon.png "..\assets\icon.png"
  SetOutPath "$INSTDIR"
  ${If} ${AtLeastWin11}
  nsExec::ExecToStack '$\"$PLUGINSDIR\ars-maintenance.exe$\" register-modern $\"$INSTDIR$\"'
  Pop $0
  Pop $1
  DetailPrint "$1"
  ${If} $0 != 0
    DetailPrint "First-menu integration is unavailable. Installing the classic Explorer menu instead."
  ${EndIf}
  ${EndIf}
!endif
  nsExec::ExecToStack '$\"$PLUGINSDIR\ars-maintenance.exe$\" sync-menu $\"$INSTDIR$\"'
  Pop $0
  Pop $1
  ${If} $0 != 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Explorer integration could not be configured.$\r$\n$1" /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  ; Keep any already-connected editor plugins (After Effects, Premiere Pro, EffectCraft) in sync.
  nsExec::ExecToStack '$\"$PLUGINSDIR\ars-maintenance.exe$\" sync-editor-plugins $\"$INSTDIR$\"'
  Pop $0
  Pop $1
  ${If} $1 != ""
    DetailPrint "$1"
  ${EndIf}
  ; "Open with" and the default apps in the Windows settings.
  WriteRegStr HKCU "Software\Classes\Ars.Video" "" "Video"
  WriteRegStr HKCU "Software\Classes\Ars.Video\DefaultIcon" "" "$INSTDIR\Ars.exe,0"
  WriteRegStr HKCU "Software\Classes\Ars.Video\Application" "ApplicationName" "Ars Player"
  WriteRegStr HKCU "Software\Classes\Ars.Video\Application" "ApplicationIcon" "$INSTDIR\Ars.exe,0"
  WriteRegStr HKCU "Software\Classes\Ars.Video\shell\open" "FriendlyAppName" "Ars Player"
  WriteRegStr HKCU "Software\Classes\Ars.Video\shell\open\command" "" '$\"$INSTDIR\Ars.exe$\" --play $\"%1$\"'
  WriteRegStr HKCU "Software\Ars\Capabilities" "ApplicationName" "Ars Player"
  WriteRegStr HKCU "Software\Ars\Capabilities" "ApplicationDescription" "Plays videos."
  WriteRegStr HKCU "Software\Ars\Capabilities" "ApplicationIcon" "$INSTDIR\Ars.exe,0"
  !include "${REGISTER_INCLUDE}"
  WriteRegStr HKCU "Software\RegisteredApplications" "Ars" "Software\Ars\Capabilities"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Section /o "Desktop shortcut" Desktop
  CreateShortcut "$DESKTOP\Ars.lnk" "$INSTDIR\Ars.exe"
SectionEnd


!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${Core} "Install Ars with its built-in File Explorer integration. Reset saved data only if you choose a fresh start."
  !insertmacro MUI_DESCRIPTION_TEXT ${Desktop} "Add an Ars shortcut to your desktop."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  Call un.RequireClosed
  Call un.UnregisterModern
  Call un.CleanIntegrationTrust
  Push $INSTDIR
  Call un.RemoveProgramFiles
  Call un.CleanData
  Call un.RemoveRegistration
SectionEnd
